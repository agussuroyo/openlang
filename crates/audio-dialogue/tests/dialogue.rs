//! The built-in DeepFilterNet3 model. Speech comes from macOS `say`, so that part runs on macOS
//! only.

use openlang_contract as contract;
use openlang_core::registry::Registry;

#[test]
#[ignore = "real models: make test-models"]
fn lowers_music_and_keeps_voices_on_time() {
    let mut registry = Registry::default();
    openlang_audio_dialogue::register(&mut registry);
    let enhancer = registry.enhancer.unwrap();
    contract::descriptor(enhancer.as_ref());
    let speech = contract::sample_speech();
    contract::enhancement(enhancer.as_ref(), speech.as_deref());
}
