//! The built-in DeepFilterNet3 model. Speech comes from macOS `say`, so that part runs on macOS
//! only.

use openlang_contract as contract;
use openlang_core::registry::Registry;

#[test]
fn lowers_music_and_keeps_voices_on_time() {
    let mut registry = Registry::default();
    openlang_audio_dialogue::register(&mut registry);
    let enhancer = registry.enhancer.unwrap();
    contract::descriptor(enhancer.as_ref());
    #[cfg(target_os = "macos")]
    let speech = Some(contract::speak(
        "Samantha",
        "Good morning everyone. Today we will review the project budget.",
    ));
    #[cfg(not(target_os = "macos"))]
    let speech: Option<Vec<f32>> = None;
    contract::enhancement(enhancer.as_ref(), speech.as_deref());
}
