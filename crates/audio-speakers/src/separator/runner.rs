//! The one place that runs VoxLock's two models, on onnxruntime with one thread each.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use openlang_core::Result;
use ort::{
    environment::Environment,
    session::Session,
    value::{DynValue, Shape, Tensor, TensorRef},
};

use crate::module::failed;

/// onnxruntime allows one environment per process, ever, so it is built under the lock and kept.
/// A failed build is tried again on the next load.
static ENVIRONMENT: Mutex<Option<&'static Environment>> = Mutex::new(None);

fn environment() -> Result<&'static Environment> {
    let mut environment = ENVIRONMENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(built) = *environment {
        return Ok(built);
    }
    let built: &'static Environment = Box::leak(Box::new(ort::init().build().map_err(failed)?));
    *environment = Some(built);
    Ok(built)
}

pub struct Model {
    enroll: Arc<Mutex<Session>>,
    /// Two, so the audio kept from before a voice was known is lifted alongside the live audio.
    /// A voice and its forks therefore lift on at most two threads at once.
    chunks: [Arc<Mutex<Session>>; 2],
}

impl Model {
    pub fn load(enroll: &Path, chunk: &Path) -> Result<Self> {
        let environment = environment()?;
        let open = |path: &Path| -> Result<Arc<Mutex<Session>>> {
            let session = Session::builder(environment)
                .map_err(failed)?
                .with_intra_threads(1)
                .map_err(failed)?
                .commit_from_file(path)
                .map_err(failed)?;
            Ok(Arc::new(Mutex::new(session)))
        };
        Ok(Self {
            enroll: open(enroll)?,
            chunks: [open(chunk)?, open(chunk)?],
        })
    }

    /// Learns the voice in `enrollment`, audio of it alone.
    pub fn learn(&self, enrollment: Vec<f32>) -> Result<Runner> {
        let length = enrollment.len();
        let audio = Tensor::from_array(([1, length], enrollment)).map_err(failed)?;
        let mut enroll = self.enroll.lock().unwrap_or_else(|e| e.into_inner());
        let outputs = enroll
            .run(ort::inputs!["enroll" => audio])
            .map_err(failed)?;
        let voice = outputs
            .into_iter()
            .map(|(_, v)| {
                let (shape, numbers) = v.try_extract_tensor::<f32>().map_err(failed)?;
                Ok((shape.clone(), numbers.to_vec()))
            })
            .collect::<Result<Vec<_>>>()?;
        let voice = <[(Shape, Vec<f32>); 3]>::try_from(voice)
            .map_err(|v| failed(format!("enrollment gave {} outputs", v.len())))?;
        Runner::new(self.chunks[0].clone(), Arc::new(voice))
    }

    fn beside(&self, chunk: &Arc<Mutex<Session>>) -> Arc<Mutex<Session>> {
        let other = usize::from(Arc::ptr_eq(chunk, &self.chunks[0]));
        self.chunks[other].clone()
    }
}

const STATE: [usize; 3] = [6, 32, 256];

fn view((shape, numbers): &(Shape, Vec<f32>)) -> Result<TensorRef<'_, f32>> {
    TensorRef::from_array_view((shape.clone(), numbers.as_slice())).map_err(failed)
}

/// One learnt voice and the model's memory of the audio heard so far.
pub struct Runner {
    chunk: Arc<Mutex<Session>>,
    voice: Arc<[(Shape, Vec<f32>); 3]>,
    memory: [DynValue; 2],
}

impl Runner {
    fn new(chunk: Arc<Mutex<Session>>, voice: Arc<[(Shape, Vec<f32>); 3]>) -> Result<Self> {
        let zero = || -> Result<DynValue> {
            let state = Tensor::from_array((STATE, vec![0.0f32; STATE.iter().product()]));
            Ok(state.map_err(failed)?.into_dyn())
        };
        Ok(Self {
            chunk,
            voice,
            memory: [zero()?, zero()?],
        })
    }

    /// The same voice, from no audio heard, on the other chunk session so both can run at once.
    /// A fork of a fork shares the first runner's session: only two lift at once without waiting.
    pub fn fork(&self, model: &Model) -> Result<Self> {
        Runner::new(model.beside(&self.chunk), self.voice.clone())
    }

    /// Hears `audio` after what it heard before; adds the voice's frames, one after another, to
    /// `frames`.
    pub fn run(&mut self, audio: &[f32], frames: &mut Vec<f32>) -> Result<()> {
        let wav = TensorRef::from_array_view(([1, audio.len()], audio)).map_err(failed)?;
        let [enroll, k, v] = &*self.voice;
        let (enroll, k, v) = (view(enroll)?, view(k)?, view(v)?);
        let [h, c] = &self.memory;
        let mut chunk = self.chunk.lock().unwrap_or_else(|e| e.into_inner());
        let outputs = chunk
            .run(ort::inputs![
                "wav" => wav,
                "enroll_n" => enroll,
                "k" => k,
                "v" => v,
                "h" => h,
                "c" => c,
            ])
            .map_err(failed)?;
        let mut outputs = outputs.into_iter().map(|(_, v)| v);
        let (Some(voice), Some(h), Some(c)) = (outputs.next(), outputs.next(), outputs.next())
        else {
            return Err(failed("separation gave too few outputs"));
        };
        let (_, voice) = voice.try_extract_tensor::<f32>().map_err(failed)?;
        frames.extend_from_slice(voice);
        self.memory = [h, c];
        Ok(())
    }
}
