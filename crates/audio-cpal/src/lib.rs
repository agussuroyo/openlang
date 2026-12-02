//! Microphone on every platform cpal supports. System audio on Windows (WASAPI loopback of the
//! default output) and Linux (the PulseAudio monitor of the default output, which PipeWire
//! serves too). macOS captures system audio in `audio-coreaudio`.

use std::sync::Arc;

use cpal::{
    BufferSize, Device, ErrorKind, FromSample, I24, SampleFormat, SizedSample, Stream,
    StreamConfig, SupportedStreamConfig, U24,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use openlang_audio_capture::RING_SECONDS;
use openlang_core::{
    Error, Result,
    domain::{AudioFormat, Origin},
    ports::{AudioSource, Capture, Descriptor},
    realtime::{self, AudioReader, AudioWriter},
    registry::Registry,
};

pub fn register(registry: &mut Registry) {
    #[cfg(any(windows, target_os = "linux"))]
    registry.sources.push(Arc::new(Cpal {
        descriptor: Descriptor {
            id: "system",
            name: "System audio",
            summary: "Films, meetings, recordings: anything this computer plays.",
            fields: vec![],
        },
        kind: Kind::System,
    }));
    registry.sources.push(Arc::new(Cpal {
        descriptor: Descriptor {
            id: "microphone",
            name: "Microphone",
            summary: "Your voice and the room around you.",
            fields: vec![],
        },
        kind: Kind::Microphone,
    }));
}

#[derive(Clone, Copy)]
enum Kind {
    Microphone,
    #[cfg(any(windows, target_os = "linux"))]
    System,
}

struct Cpal {
    descriptor: Descriptor,
    kind: Kind,
}

impl Kind {
    /// The default device this capture follows; system audio records the default output.
    fn default_device(self, host: &cpal::Host) -> Option<Device> {
        match self {
            Kind::Microphone => host.default_input_device(),
            #[cfg(any(windows, target_os = "linux"))]
            Kind::System => host.default_output_device(),
        }
    }

    fn missing(self) -> Error {
        let what = match self {
            Kind::Microphone => "no microphone found",
            #[cfg(any(windows, target_os = "linux"))]
            Kind::System => "no speakers or headphones found",
        };
        Error::Device(what.into())
    }

    /// The device to record, its format, and the id of the default device it follows.
    fn device(self, host: &cpal::Host) -> Result<(Device, SupportedStreamConfig, Option<String>)> {
        let default = self.default_device(host).ok_or_else(|| self.missing())?;
        let followed = id(&default);
        match self {
            Kind::Microphone => {
                let config = default.default_input_config().map_err(|e| self.failed(e))?;
                Ok((default, config, followed))
            }
            // An input stream on an output device records what it plays.
            #[cfg(windows)]
            Kind::System => {
                let config = default
                    .default_output_config()
                    .map_err(|e| self.failed(e))?;
                Ok((default, config, followed))
            }
            #[cfg(target_os = "linux")]
            Kind::System => {
                let sink = followed.as_deref().ok_or_else(|| self.missing())?;
                let monitor = format!("{sink}.monitor");
                let device = host
                    .input_devices()
                    .map_err(|e| self.failed(e))?
                    .find(|d| d.id().is_ok_and(|id| id.id() == monitor))
                    .ok_or_else(|| {
                        Error::Device("system audio needs PulseAudio or PipeWire".into())
                    })?;
                let config = device.default_input_config().map_err(|e| self.failed(e))?;
                Ok((device, config, followed))
            }
        }
    }

    fn failed(self, e: cpal::Error) -> Error {
        match (denied(&e), self) {
            (true, Kind::Microphone) => Error::Permission(Origin::Microphone),
            #[cfg(any(windows, target_os = "linux"))]
            (true, Kind::System) => Error::Permission(Origin::System),
            _ => Error::Device(e.to_string()),
        }
    }
}

fn id(device: &Device) -> Option<String> {
    device.id().ok().map(|id| id.id().to_owned())
}

/// PulseAudio delivers record data in chunks of about 2 s unless asked for less.
fn buffer_size(rate: u32) -> BufferSize {
    if cfg!(target_os = "linux") {
        BufferSize::Fixed(rate / 50)
    } else {
        BufferSize::Default
    }
}

const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

/// WASAPI never reports `PermissionDenied`: a microphone blocked in the Windows privacy settings
/// fails with `E_ACCESSDENIED`, which cpal keeps only as the `io::Error` text ending its message.
fn denied(e: &cpal::Error) -> bool {
    e.kind() == ErrorKind::PermissionDenied
        || cfg!(windows)
            && e.to_string()
                .ends_with(&format!("(os error {E_ACCESSDENIED})"))
}

struct Running {
    _watch: follow::Watch,
    _stream: Stream,
    _silence: Option<Stream>,
}
impl Capture for Running {}

/// Reopens the session on a new default device; cpal keeps capturing the old one otherwise.
#[cfg(target_os = "macos")]
mod follow {
    use cidre::core_audio as ca;
    use openlang_audio_capture::listener::{self, Listener};
    use openlang_core::{Error, Result, realtime::Invalidator};

    pub struct Watch {
        _listener: Listener<Invalidator>,
    }

    impl Watch {
        /// macOS registers only the microphone here.
        pub fn new(invalidator: Invalidator) -> Result<Self> {
            let address = ca::PropSelector::HW_DEFAULT_INPUT_DEVICE.global_addr();
            listener::invalidate_on_change(*ca::System::OBJ, address, invalidator)
                .map(|listener| Self {
                    _listener: listener,
                })
                .map_err(|e| Error::Device(format!("default input listener: {e:?}")))
        }
    }
}

/// Reopens the session on a new default device. cpal has no portable change notification, so
/// a small thread compares the default once a second.
#[cfg(not(target_os = "macos"))]
mod follow {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering::Relaxed},
        },
        thread::{self, JoinHandle},
        time::Duration,
    };

    use openlang_core::realtime::Invalidator;

    use crate::{Kind, id};

    pub struct Watch {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Watch {
        /// `first` is the default when the capture chose its device.
        pub fn new(kind: Kind, first: Option<String>, invalidator: Invalidator) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let thread = thread::spawn(move || {
                let host = cpal::default_host();
                loop {
                    thread::park_timeout(Duration::from_secs(1));
                    if stopped.load(Relaxed) {
                        return;
                    }
                    if kind.default_device(&host).as_ref().and_then(id) != first {
                        invalidator.invalidate();
                        return;
                    }
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
            if let Some(thread) = self.thread.take() {
                thread.thread().unpark();
                // The capture is closing; a watcher that panicked has nothing left to follow.
                let _ = thread.join();
            }
        }
    }
}

/// Windows loopback delivers nothing while no app plays, so the last words would never be
/// followed by the pause that ends them. Playing silence on the same device keeps it delivering.
#[cfg(windows)]
fn keep_delivering(
    kind: Kind,
    device: &Device,
    supported: &SupportedStreamConfig,
) -> Result<Option<Stream>> {
    let format = supported.sample_format();
    // Zero bytes are silence only for signed and float samples.
    if !(format.is_float() || format.is_int()) {
        return Ok(None);
    }
    let stream = device
        .build_output_stream_raw(
            supported.config(),
            format,
            |data: &mut cpal::Data, _: &_| data.bytes_mut().fill(0),
            |_| {},
            None,
        )
        .map_err(|e| kind.failed(e))?;
    stream.play().map_err(|e| kind.failed(e))?;
    Ok(Some(stream))
}

fn build<T>(
    device: &Device,
    config: StreamConfig,
    mut writer: AudioWriter,
) -> std::result::Result<Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let invalidator = writer.invalidator();
    device.build_input_stream(
        config,
        move |data: &[T], _: &_| {
            writer.write_iter(data.iter().map(|s| f32::from_sample_(*s)));
        },
        // A rerouted stream keeps capturing; `follow` reopens on a new default.
        move |e: cpal::Error| match e.kind() {
            ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied => {}
            _ => invalidator.invalidate(),
        },
        None,
    )
}

/// Every PCM format the PulseAudio, ALSA and WASAPI hosts deliver.
fn build_any(
    device: &Device,
    format: SampleFormat,
    config: StreamConfig,
    writer: AudioWriter,
) -> std::result::Result<Stream, cpal::Error> {
    match format {
        SampleFormat::I8 => build::<i8>(device, config, writer),
        SampleFormat::U8 => build::<u8>(device, config, writer),
        SampleFormat::I16 => build::<i16>(device, config, writer),
        SampleFormat::U16 => build::<u16>(device, config, writer),
        SampleFormat::I24 => build::<I24>(device, config, writer),
        SampleFormat::U24 => build::<U24>(device, config, writer),
        SampleFormat::I32 => build::<i32>(device, config, writer),
        SampleFormat::U32 => build::<u32>(device, config, writer),
        SampleFormat::I64 => build::<i64>(device, config, writer),
        SampleFormat::F32 => build::<f32>(device, config, writer),
        SampleFormat::F64 => build::<f64>(device, config, writer),
        other => Err(cpal::Error::with_message(
            ErrorKind::UnsupportedConfig,
            format!("unsupported sample format {other}"),
        )),
    }
}

impl AudioSource for Cpal {
    fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    fn origin(&self) -> Origin {
        match self.kind {
            Kind::Microphone => Origin::Microphone,
            #[cfg(any(windows, target_os = "linux"))]
            Kind::System => Origin::System,
        }
    }

    fn open(&self) -> Result<(AudioReader, Box<dyn Capture>)> {
        // Capture always follows the default device.
        let host = cpal::default_host();
        #[cfg_attr(target_os = "macos", allow(unused_variables))]
        let (device, supported, first) = self.kind.device(&host)?;
        let format = AudioFormat {
            sample_rate: supported.sample_rate(),
            channels: supported.channels(),
        };
        #[cfg(windows)]
        let silence = match self.kind {
            Kind::System => keep_delivering(self.kind, &device, &supported)?,
            Kind::Microphone => None,
        };
        #[cfg(not(windows))]
        let silence = None;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        // The stream owns its writer, so a retry needs a new channel.
        let start = |buffer_size| {
            let (writer, reader) = realtime::channel(format, RING_SECONDS);
            let invalidator = writer.invalidator();
            let config = StreamConfig {
                buffer_size,
                ..config
            };
            build_any(&device, sample_format, config, writer)
                .map(|stream| (stream, reader, invalidator))
        };
        let buffer = buffer_size(format.sample_rate);
        let (stream, reader, invalidator) = match start(buffer) {
            // ALSA refuses a fixed size outside the device's period range.
            Err(e) if e.kind() == ErrorKind::UnsupportedConfig && buffer != BufferSize::Default => {
                start(BufferSize::Default)
            }
            started => started,
        }
        .map_err(|e| self.kind.failed(e))?;
        #[cfg(target_os = "macos")]
        let watch = follow::Watch::new(invalidator)?;
        #[cfg(not(target_os = "macos"))]
        let watch = follow::Watch::new(self.kind, first, invalidator);
        stream.play().map_err(|e| self.kind.failed(e))?;
        Ok((
            reader,
            Box::new(Running {
                _watch: watch,
                _stream: stream,
                _silence: silence,
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_denied_is_a_permission_error() {
        let e = cpal::Error::from(ErrorKind::PermissionDenied);
        assert!(matches!(Kind::Microphone.failed(e), Error::Permission(_)));
    }

    #[test]
    fn access_denied_is_a_permission_error_only_on_windows() {
        // cpal's WASAPI host keeps E_ACCESSDENIED only as the text of its `io::Error`.
        let os_error = std::io::Error::from_raw_os_error(E_ACCESSDENIED);
        let e = cpal::Error::with_message(
            ErrorKind::BackendError,
            format!("Failed to get audio client: {os_error}"),
        );
        let permission = matches!(Kind::Microphone.failed(e), Error::Permission(_));
        assert_eq!(permission, cfg!(windows));
        let other = std::io::Error::from_raw_os_error(5).to_string();
        let other = cpal::Error::with_message(ErrorKind::BackendError, other);
        assert!(matches!(Kind::Microphone.failed(other), Error::Device(_)));
    }
}
