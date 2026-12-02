use std::{collections::BTreeMap, fs, io::ErrorKind, path::PathBuf};

use openlang_core::{
    Error, Result,
    domain::Speakers,
    ports::{Descriptor, FieldKind, Options, SecretStore},
    registry::Registry,
    session::{self, Choice, Plan},
};
use serde::{Deserialize, Serialize};

use crate::{
    placement::{Edge, Place},
    windows::CAPTION_SIZE,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(default)]
pub struct Settings {
    pub sources: Vec<String>,
    /// `None` asks the recognizer to detect the language.
    pub source_language: Option<String>,
    /// The language heard last. With Auto, recognition starts in it before detection.
    pub heard_language: Option<String>,
    pub target_language: String,
    /// In order of preference; the rest are fallbacks.
    pub stt: Vec<String>,
    pub translators: Vec<String>,
    pub options: BTreeMap<String, Options>,
    pub allow_network: bool,
    pub subtitle: SubtitleStyle,
    /// The caption ignores the mouse; the controls never do.
    pub click_through: bool,
    pub caption_place: Place,
    /// The width people gave the caption, in points; its page sets the height.
    pub caption_width: f64,
    pub island_place: Place,
    pub island_mode: IslandMode,
    /// Three bars on the controls that move with the sound while listening.
    pub sound_bars: bool,
    /// Starts and stops from any app, in the format of `hotkey::parse`.
    pub hotkey: String,
    pub speakers: Speakers,
    pub history: HistorySettings,
}

/// Finished lines saved on this computer, never sent anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(default)]
pub struct HistorySettings {
    pub save: bool,
    /// Sessions older than this are removed when the app starts.
    pub keep_days: u32,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            save: true,
            keep_days: 30,
        }
    }
}

/// How subtitles look. The caption window turns each field into CSS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(default)]
pub struct SubtitleStyle {
    pub show: SubtitleShow,
    pub text_size: u32,
    /// `None` uses the system font.
    pub font: Option<String>,
    pub color: String,
    /// A blurred, see-through panel behind the text, so it reads over bright video too.
    pub backdrop: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SubtitleShow {
    Both,
    Translation,
    Original,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            show: SubtitleShow::Both,
            text_size: 11,
            font: None,
            color: "#ffffff".into(),
            backdrop: true,
        }
    }
}

/// The smallest and largest subtitle text size, in pixels.
pub const TEXT_SIZE: (u32, u32) = (11, 40);

impl SubtitleStyle {
    /// Both lines now share one size: the one the smaller original line had.
    fn original_size(self) -> Self {
        Self {
            text_size: (f64::from(self.text_size) * 0.8).round() as u32,
            ..self
        }
        .fit()
    }

    /// Keeps hand-edited values from breaking the caption CSS.
    fn fit(self) -> Self {
        let is_hex = |c: &str| {
            c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit())
        };
        let is_font_name = |f: &String| {
            !f.trim().is_empty()
                && f.chars()
                    .all(|x| x.is_alphanumeric() || x == ' ' || x == '-')
        };
        Self {
            text_size: self.text_size.clamp(TEXT_SIZE.0, TEXT_SIZE.1),
            font: self.font.filter(is_font_name),
            color: if is_hex(&self.color) {
                self.color
            } else {
                Self::default().color
            },
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum IslandMode {
    Always,
    HideListening,
    /// Only for downloads, permission requests and errors.
    Problems,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sources: vec![],
            source_language: None,
            heard_language: None,
            target_language: "id".into(),
            stt: vec![],
            translators: vec![],
            options: BTreeMap::new(),
            allow_network: false,
            subtitle: SubtitleStyle::default(),
            click_through: false,
            caption_place: Place::preset(Edge::Middle, Edge::End),
            caption_width: CAPTION_SIZE.0,
            // A corner, because the middle of the screen is where people look.
            island_place: Place::preset(Edge::End, Edge::Start),
            island_mode: IslandMode::Always,
            sound_bars: true,
            hotkey: crate::hotkey::DEFAULT.into(),
            speakers: Speakers::default(),
            history: HistorySettings::default(),
        }
    }
}

impl Settings {
    /// Fills gaps, drops modules no longer installed and values that would break the caption.
    pub fn fit(mut self, r: &Registry) -> Self {
        fn keep(chosen: &mut Vec<String>, installed: &[&str]) {
            chosen.retain(|id| installed.contains(&id.as_str()));
            if chosen.is_empty()
                && let Some(first) = installed.first()
            {
                chosen.push((*first).to_owned());
            }
        }
        let ids = |d: &Descriptor| d.id;
        keep(
            &mut self.sources,
            &r.sources
                .iter()
                .map(|x| ids(x.descriptor()))
                .collect::<Vec<_>>(),
        );
        keep(
            &mut self.stt,
            &r.stt
                .iter()
                .map(|x| ids(x.descriptor()))
                .collect::<Vec<_>>(),
        );
        keep(
            &mut self.translators,
            &r.translators
                .iter()
                .map(|x| ids(x.descriptor()))
                .collect::<Vec<_>>(),
        );
        self.subtitle = self.subtitle.fit();
        self.history.keep_days = self.history.keep_days.clamp(1, 3650);
        if crate::hotkey::parse(&self.hotkey).is_err() {
            self.hotkey = crate::hotkey::DEFAULT.into();
        }
        if !speaker_levels(r).contains(&self.speakers) {
            self.speakers = Speakers::Labels;
        }
        self
    }

    /// A custom place saved in points would land elsewhere read as pixels; the same part of the
    /// main display is the closest safe spot.
    fn without_point_places(self) -> Self {
        let corner = |p: Place| match p {
            Place::Custom { h, v, .. } => Place::preset(h, v),
            preset => preset,
        };
        Self {
            caption_place: corner(self.caption_place),
            island_place: corner(self.island_place),
            ..self
        }
    }

    /// What changing to `new` asks for. Every field is named, so a new one must choose here.
    pub fn changes(&self, new: &Self) -> Changes {
        let Self {
            sources,
            source_language,
            heard_language: _,
            target_language,
            stt,
            translators,
            options,
            allow_network,
            subtitle,
            click_through: _,
            caption_place: _,
            caption_width: _,
            island_place: _,
            island_mode: _,
            sound_bars: _,
            hotkey,
            speakers,
            // Keeping is read at app start, saving by the history writer of each line.
            history: _,
        } = self;
        Changes {
            pipeline: *sources != new.sources
                || *source_language != new.source_language
                || *target_language != new.target_language
                || *stt != new.stt
                || *translators != new.translators
                || *options != new.options
                || *allow_network != new.allow_network
                || *speakers != new.speakers,
            hotkey: *hotkey != new.hotkey,
            backdrop: subtitle.backdrop != new.subtitle.backdrop,
        }
    }

    /// What the Settings window `sent`, except what the windows and the session own: a copy the
    /// window read earlier never moves the windows back or forgets the language heard.
    pub fn edited(&self, sent: Self) -> Self {
        let Self {
            sources,
            source_language,
            heard_language: _,
            target_language,
            stt,
            translators,
            options,
            allow_network,
            subtitle,
            click_through,
            caption_place: _,
            caption_width: _,
            island_place: _,
            island_mode,
            sound_bars,
            hotkey,
            speakers,
            history,
        } = sent;
        Self {
            sources,
            source_language,
            heard_language: self.heard_language.clone(),
            target_language,
            stt,
            translators,
            options,
            allow_network,
            subtitle,
            click_through,
            caption_place: self.caption_place.clone(),
            caption_width: self.caption_width,
            island_place: self.island_place.clone(),
            island_mode,
            sound_bars,
            hotkey,
            speakers,
            history,
        }
    }

    pub fn plan(&self, r: &Registry, secrets: &dyn SecretStore) -> Result<Plan> {
        let choose = |id: &String, d: &Descriptor| -> Result<Choice> {
            Ok(Choice {
                id: id.clone(),
                options: self.options_for(d, secrets)?,
            })
        };
        Ok(Plan {
            sources: self.sources.clone(),
            stt: self
                .stt
                .iter()
                .map(|id| choose(id, r.stt(id)?.descriptor()))
                .collect::<Result<_>>()?,
            translators: self
                .translators
                .iter()
                .map(|id| choose(id, r.translator(id)?.descriptor()))
                .collect::<Result<_>>()?,
            source_language: self.source_language.clone(),
            language_hint: self.heard_language.clone(),
            target_language: self.target_language.clone(),
            allow_network: self.allow_network,
            partial_interval: session::PARTIAL_INTERVAL,
            speakers: self.speakers,
        })
    }

    pub fn options_for(&self, d: &Descriptor, secrets: &dyn SecretStore) -> Result<Options> {
        let mut options = self.options.get(d.id).cloned().unwrap_or_default();
        for f in d.fields.iter().filter(|f| f.kind == FieldKind::Secret) {
            if let Some(v) = secrets.get(&secret_key(d.id, f.key))? {
                options.insert(f.key.to_owned(), v);
            }
        }
        Ok(options)
    }
}

/// What a settings change asks of the running app, beyond placing the windows again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Changes {
    /// A running session has to restart to honour it.
    pub pipeline: bool,
    pub hotkey: bool,
    /// The blur behind the caption was switched on or off.
    pub backdrop: bool,
}

/// The speaker levels this computer can run: Separate needs a separator.
pub fn speaker_levels(r: &Registry) -> Vec<Speakers> {
    let mut levels = vec![Speakers::Off, Speakers::Labels];
    if r.separator.is_some() {
        levels.push(Speakers::Separate);
    }
    levels
}

pub fn secret_key(provider: &str, field: &str) -> String {
    format!("{provider}/{field}")
}

/// The file format `save` writes. Files from before versioning are format 1.
/// 2: on Windows a custom place is in desktop pixels, no longer in points (`placement`).
/// 3: the original line is as big as the translation; it was drawn at 0.8 of `text_size`.
/// 4: `caption_width` instead of `caption_size`; the caption's page sets its height.
const SCHEMA: u32 = 4;

/// What goes to disk: the settings plus the format they are in.
#[derive(Serialize)]
struct Stored<'a> {
    version: u32,
    #[serde(flatten)]
    settings: &'a Settings,
}

/// Settings from file bytes, or why they cannot be used.
fn parse(bytes: &[u8]) -> std::result::Result<Settings, String> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(1);
    if version > u64::from(SCHEMA) {
        return Err(format!("written by a newer OpenLang (format {version})"));
    }
    if version < 4
        && let Some(width) = value.pointer("/caption_size/0").and_then(|w| w.as_f64())
    {
        value["caption_width"] = width.into();
    }
    let mut settings: Settings = serde_json::from_value(value).map_err(|e| e.to_string())?;
    if version < 2 && cfg!(windows) {
        settings = settings.without_point_places();
    }
    if version < 3 {
        settings.subtitle = settings.subtitle.original_size();
    }
    Ok(settings)
}

pub struct SettingsFile(pub PathBuf);

impl SettingsFile {
    pub fn load(&self, r: &Registry) -> Settings {
        let settings = match fs::read(&self.0) {
            Ok(bytes) => parse(&bytes).unwrap_or_else(|why| {
                self.set_aside(&why);
                Settings::default()
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Settings::default(),
            Err(e) => {
                eprintln!("settings: cannot read {}: {e}", self.0.display());
                Settings::default()
            }
        };
        settings.fit(r)
    }

    pub fn save(&self, s: &Settings) -> Result<()> {
        if let Some(dir) = self.0.parent() {
            fs::create_dir_all(dir).map_err(config)?;
        }
        let stored = Stored {
            version: SCHEMA,
            settings: s,
        };
        let json = serde_json::to_vec_pretty(&stored).map_err(config)?;
        // Write beside, then rename, so a crash never leaves half a file.
        let temporary = self.0.with_extension("tmp");
        fs::write(&temporary, json).map_err(config)?;
        fs::rename(&temporary, &self.0).map_err(config)
    }

    /// Moves an unusable file out of the way, so the next save cannot destroy it.
    fn set_aside(&self, why: &str) {
        let backup = self.0.with_extension("json.bak");
        match fs::rename(&self.0, &backup) {
            Ok(()) => eprintln!("settings: {why}; kept as {}", backup.display()),
            Err(e) => eprintln!("settings: {why}; could not keep it: {e}"),
        }
    }
}

fn config(e: impl std::fmt::Display) -> Error {
    Error::Config(e.to_string())
}

/// The operating system's own password store.
pub struct Keychain(pub &'static str);

impl SecretStore for Keychain {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let entry = keyring::Entry::new(self.0, key).map_err(failed)?;
        match entry.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(failed(e)),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        let entry = keyring::Entry::new(self.0, key).map_err(failed)?;
        if !value.is_empty() {
            return entry.set_password(value).map_err(failed);
        }
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(failed(e)),
        }
    }
}

fn failed(e: keyring::Error) -> Error {
    match e {
        keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_) => {
            Error::Config(format!(
                "no system keychain to keep keys in ({e}). On Linux, install and unlock \
                 GNOME Keyring or KWallet"
            ))
        }
        e => Error::Config(format!("keychain: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("openlang-{}-{name}.json", std::process::id()))
    }

    #[test]
    fn settings_survive_a_round_trip_and_drop_missing_modules() {
        let path = temp("round-trip");
        let file = SettingsFile(path.clone());
        let registry = Registry::default();
        let saved = Settings {
            target_language: "ja".into(),
            stt: vec!["gone".into()],
            ..file.load(&registry)
        };
        file.save(&saved).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        let loaded = file.load(&registry);
        fs::remove_file(path).unwrap();
        assert!(written.contains(&format!(r#""version": {SCHEMA}"#)));
        assert_eq!(loaded.target_language, "ja");
        assert!(!loaded.stt.contains(&"gone".into()));
    }

    #[test]
    fn files_from_before_versioning_still_load() {
        let s = parse(br#"{"target_language":"ja"}"#).unwrap();
        assert_eq!(s.target_language, "ja");
    }

    #[test]
    fn text_size_becomes_the_size_the_original_had() {
        let s = parse(br#"{"version":2,"subtitle":{"text_size":20}}"#).unwrap();
        assert_eq!(s.subtitle.text_size, 16);
        let s = parse(br#"{"version":2,"subtitle":{"text_size":12}}"#).unwrap();
        assert_eq!(s.subtitle.text_size, 11);
        let s = parse(br#"{"version":3,"subtitle":{"text_size":20}}"#).unwrap();
        assert_eq!(s.subtitle.text_size, 20);
    }

    #[test]
    fn the_caption_keeps_the_width_it_had() {
        let s = parse(br#"{"version":3,"caption_size":[640.0,90.0]}"#).unwrap();
        assert_eq!(s.caption_width, 640.0);
    }

    #[test]
    fn points_places_become_the_same_part_of_the_screen() {
        let s = Settings {
            caption_place: Place::Custom {
                x: 900.0,
                y: 700.0,
                h: Edge::Middle,
                v: Edge::End,
            },
            ..Settings::default()
        }
        .without_point_places();
        assert_eq!(s.caption_place, Place::preset(Edge::Middle, Edge::End));
        assert_eq!(s.island_place, Settings::default().island_place);
    }

    #[test]
    fn unusable_files_are_refused() {
        assert!(parse(br#"{"version":99}"#).is_err());
        assert!(parse(b"{ not json").is_err());
    }

    #[test]
    fn a_broken_file_is_kept_aside_not_overwritten() {
        let path = temp("broken");
        let backup = path.with_extension("json.bak");
        fs::write(&path, b"{ not json").unwrap();
        let registry = Registry::default();
        let loaded = SettingsFile(path.clone()).load(&registry);
        let kept = fs::read(&backup).unwrap();
        fs::remove_file(backup).unwrap();
        assert_eq!(loaded.target_language, Settings::default().target_language);
        assert!(!path.exists());
        assert_eq!(kept, b"{ not json");
    }

    #[test]
    fn only_pipeline_fields_restart_the_session() {
        let a = Settings::default();
        let changed = |edit: fn(&mut Settings)| {
            let mut b = a.clone();
            edit(&mut b);
            assert_ne!(a, b, "the edit must change something");
            a.changes(&b)
        };
        let restarts: [fn(&mut Settings); 8] = [
            |s| s.sources = vec!["mic".into()],
            |s| s.source_language = Some("en".into()),
            |s| s.target_language = "ja".into(),
            |s| s.stt = vec!["whisper".into()],
            |s| s.translators = vec!["bergamot".into()],
            |s| {
                s.options.insert("whisper".into(), Options::new());
            },
            |s| s.allow_network = true,
            |s| s.speakers = Speakers::Off,
        ];
        for edit in restarts {
            assert!(changed(edit).pipeline);
        }
        let keeps: [fn(&mut Settings); 15] = [
            |s| s.heard_language = Some("en".into()),
            |s| s.subtitle.show = SubtitleShow::Translation,
            |s| s.subtitle.font = Some("Helvetica Neue".into()),
            |s| s.subtitle.text_size = 40,
            |s| s.subtitle.backdrop = false,
            |s| s.click_through = true,
            |s| s.caption_place = Place::preset(Edge::Start, Edge::Start),
            |s| s.caption_width = 600.0,
            |s| s.island_place = Place::preset(Edge::Start, Edge::Start),
            |s| s.island_mode = IslandMode::Problems,
            |s| s.sound_bars = false,
            |s| s.hotkey = "Ctrl+Alt+KeyT".into(),
            |s| s.history.save = false,
            |s| s.history.keep_days = 7,
            |s| s.subtitle.color = "#ffcc00".into(),
        ];
        for edit in keeps {
            assert!(!changed(edit).pipeline);
        }
        assert!(changed(|s| s.hotkey = "Ctrl+Alt+KeyT".into()).hotkey);
        assert!(changed(|s| s.subtitle.backdrop = false).backdrop);
        assert!(!changed(|s| s.subtitle.text_size = 40).backdrop);
    }

    #[test]
    fn an_edit_keeps_what_the_windows_and_session_own() {
        let now = Settings {
            heard_language: Some("en".into()),
            caption_width: 600.0,
            caption_place: Place::preset(Edge::Start, Edge::Start),
            island_place: Place::preset(Edge::Middle, Edge::End),
            ..Settings::default()
        };
        let sent = Settings {
            target_language: "ja".into(),
            ..Settings::default()
        };
        let edited = now.edited(sent);
        assert_eq!(edited.target_language, "ja");
        assert_eq!(edited.heard_language, now.heard_language);
        assert_eq!(edited.caption_width, now.caption_width);
        assert_eq!(edited.caption_place, now.caption_place);
        assert_eq!(edited.island_place, now.island_place);
    }

    #[test]
    fn an_unusable_hotkey_falls_back_to_the_default() {
        let registry = Registry::default();
        let fitted = Settings {
            hotkey: "KeyL".into(),
            ..Settings::default()
        }
        .fit(&registry);
        assert_eq!(fitted.hotkey, crate::hotkey::DEFAULT);
    }

    #[test]
    fn separate_voices_become_labels_without_a_separator() {
        let registry = Registry::default();
        let fitted = Settings::default().fit(&registry);
        assert_eq!(fitted.speakers, Speakers::Labels);
        let off = Settings {
            speakers: Speakers::Off,
            ..Settings::default()
        };
        assert_eq!(off.fit(&registry).speakers, Speakers::Off);
    }

    #[test]
    fn bad_subtitle_values_fall_back() {
        let fitted = SubtitleStyle {
            text_size: 400,
            font: Some("x;}body{".into()),
            color: "red;}".into(),
            ..SubtitleStyle::default()
        }
        .fit();
        assert_eq!(fitted.text_size, 40);
        assert_eq!(fitted.font, None);
        assert_eq!(fitted.color, "#ffffff");

        let kept = SubtitleStyle {
            font: Some("Helvetica Neue".into()),
            color: "#FFCC00".into(),
            ..SubtitleStyle::default()
        }
        .fit();
        assert_eq!(kept.font.as_deref(), Some("Helvetica Neue"));
        assert_eq!(kept.color, "#FFCC00");
    }
}
