//! Per-scene files: everything tied to one splat scene lives in
//! `scenes/<hash>.toml` next to `config.toml` (default `~/.config/wayr/scenes/`), where
//! `<hash>` is the first 16 hex digits of the scene file's SHA-256:
//!
//! - `[source]`: the scene file's path, size, modification time and full SHA-256;
//! - `[placement]`: how the scene sits in the world (the keys of `[environment.splat]`
//!   without `path`). Yours to edit: it applies live, and wAyR never changes it;
//! - `[[rostrum]]` and `[[panel]]`: rostrums bound at runtime and saved panels, written
//!   by wAyR (at most once a second while panels move).
//!
//! `config.toml` stays app configuration; it only says which scene to show. A scene seen
//! for the first time gets a new file, its placement seeded from the config (see
//! `Config::seed_placement`). Without a splat scene, `no-scene.toml` holds the state.
//!
//! The hash comes from the loader, which reads the whole file anyway. So that windows
//! opened at startup land in the right scene before it has loaded, the file whose
//! `[source]` matches the configured path, size and modification time is used at once;
//! the hash confirms it (or switches) when the scene has loaded.
//!
//! Before scene files, rostrums and panels were in `$XDG_STATE_HOME/wayr/`. The first
//! scene file written takes them over, and the old files are renamed `*.migrated`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    config::SplatConfig, panel_store::PanelEntry, panel_store::PanelStore, rostrum::RostrumEntry,
    state::WayrState,
};

/// The file for state without a splat scene.
pub const NO_SCENE: &str = "no-scene";
/// Hex digits of the SHA-256 in a scene file's name.
const KEY_LEN: usize = 16;

/// Which scene file a scene file belongs to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub path: String,
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: u64,
    pub sha256: String,
}

impl Source {
    /// Path, size and modification time of `path` (the hash comes later).
    fn stat(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(Self {
            path: path.to_string_lossy().into_owned(),
            size: meta.len(),
            modified,
            sha256: String::new(),
        })
    }

    fn same_file(&self, other: &Self) -> bool {
        self.path == other.path && self.size == other.size && self.modified == other.modified
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SceneFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement: Option<SplatConfig>,
    #[serde(default, rename = "rostrum", skip_serializing_if = "Vec::is_empty")]
    rostrums: Vec<RostrumEntry>,
    #[serde(default, rename = "panel", skip_serializing_if = "Vec::is_empty")]
    panels: Vec<PanelEntry>,
}

/// The shown scene's file (lives in `WayrState`).
#[derive(Default)]
pub struct SceneStore {
    /// `scenes/` next to the config file.
    pub dir: Option<PathBuf>,
    /// The file's name without `.toml`: a hash prefix or `NO_SCENE`. None while the shown
    /// scene's hash isn't known yet; nothing is written until it is.
    pub key: Option<String>,
    source: Option<Source>,
    /// Where the shown scene sits in the world (no path).
    pub placement: SplatConfig,
    /// The file's text as last written or read, to tell our own writes from edits.
    last_text: Option<String>,
    /// The file couldn't be parsed: don't overwrite it until it can.
    broken: bool,
    /// The in-memory state came from the pre-scene-file state files.
    migrating: bool,
}

impl SceneStore {
    pub fn file(&self) -> Option<PathBuf> {
        Some(
            self.dir
                .as_ref()?
                .join(format!("{}.toml", self.key.as_ref()?)),
        )
    }

    fn path_for(&self, key: &str) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(format!("{key}.toml")))
    }

    /// Read and parse a scene file; None if missing or malformed (logged).
    fn read(path: &Path) -> Option<(SceneFile, String)> {
        let text = std::fs::read_to_string(path).ok()?;
        match toml::from_str::<SceneFile>(&text) {
            Ok(file) => Some((file, text)),
            Err(err) => {
                tracing::error!(file = %path.display(), "scene file: {err}");
                None
            }
        }
    }

    /// The scene file whose `[source]` is the same path, size and modification time.
    fn find_by_source(&self, source: &Source) -> Option<String> {
        let dir = std::fs::read_dir(self.dir.as_ref()?).ok()?;
        dir.filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "toml"))
            .find_map(|p| {
                let (file, _) = Self::read(&p)?;
                file.source
                    .filter(|s| s.same_file(source))
                    .and_then(|_| Some(p.file_stem()?.to_string_lossy().into_owned()))
            })
    }

    /// Whether no scene file exists yet (the old state files are then migrated).
    fn is_empty(&self) -> bool {
        let Some(dir) = &self.dir else {
            return false;
        };
        std::fs::read_dir(dir).map_or(true, |d| {
            !d.filter_map(Result::ok)
                .any(|e| e.path().extension().is_some_and(|x| x == "toml"))
        })
    }

    /// Write the file: our rostrums and panels, the placement as it is on disk (the
    /// user's), else ours.
    fn write(&mut self, rostrums: Vec<RostrumEntry>, panels: Vec<PanelEntry>) {
        let Some(path) = self.file() else {
            return;
        };
        if self.broken {
            if Self::read(&path).is_none() {
                tracing::warn!(file = %path.display(), "scene file has errors; not saving");
                return;
            }
            self.broken = false;
        }
        if let Some((disk, _)) = Self::read(&path)
            && let Some(placement) = disk.placement
        {
            self.placement = placement;
        }
        let file = SceneFile {
            source: self.source.clone(),
            placement: (self.key.as_deref() != Some(NO_SCENE)).then(|| SplatConfig {
                path: None,
                ..self.placement.clone()
            }),
            rostrums,
            panels,
        };
        let body = match toml::to_string(&file) {
            Ok(body) => body,
            Err(err) => {
                tracing::error!(%err, "can't serialize the scene file");
                return;
            }
        };
        let scene = self.source.as_ref().map_or("none", |s| s.path.as_str());
        let text = format!(
            "# wAyR scene file for: {scene}\n\
             # [placement] is yours: edits apply live. wAyR rewrites [[rostrum]] and\n\
             # [[panel]] (rostrums bound at runtime, saved panels) as they change.\n\n{body}"
        );
        if self.last_text.as_deref() == Some(text.as_str()) {
            return;
        }
        let tmp = path.with_extension("toml.tmp");
        let res = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
            .and_then(|()| std::fs::write(&tmp, &text))
            .and_then(|()| std::fs::rename(&tmp, &path));
        match res {
            Ok(()) => {
                self.last_text = Some(text);
                if self.migrating {
                    self.migrating = false;
                    migrate_done();
                }
            }
            Err(err) => tracing::warn!(?err, file = %path.display(), "failed to save the scene"),
        }
    }
}

/// Rename the old state files once their contents are in a scene file.
fn migrate_done() {
    let paths = [
        crate::rostrum::legacy_path(),
        crate::panel_store::legacy_path(),
    ];
    for path in paths.into_iter().flatten().filter(|p| p.exists()) {
        let to = path.with_extension("migrated");
        match std::fs::rename(&path, &to) {
            Ok(()) => tracing::info!(from = %path.display(), "state migrated to the scene file"),
            Err(err) => tracing::warn!(?err, path = %path.display(), "can't rename old state"),
        }
    }
}

/// The key for a SHA-256 hex digest.
fn key_for(hash: &str) -> String {
    hash.chars().take(KEY_LEN).collect()
}

impl WayrState {
    /// At startup, before any window opens: pick the scene file for the configured scene
    /// (by path, size and modification time; the hash confirms it once loaded), or hold
    /// the state in memory until the hash is known.
    pub fn init_scene(&mut self) {
        let config_dir = self
            .config_path
            .clone()
            .or_else(crate::config::Config::path)
            .and_then(|p| p.parent().map(Path::to_path_buf));
        self.scene.dir = config_dir.map(|d| d.join("scenes"));
        let migrate = self.scene.is_empty();
        match self.config.splat_path() {
            Some(path) => {
                let found = Source::stat(&path).and_then(|s| {
                    let key = self.scene.find_by_source(&s)?;
                    Some((key, s))
                });
                match found {
                    Some((key, _)) => self.open_scene(&key, None),
                    None => {
                        // Unknown until loaded: seed now, write once the hash is known.
                        self.scene.key = None;
                        self.scene.placement = self.config.seed_placement();
                        if migrate {
                            self.load_legacy_state();
                        }
                    }
                }
            }
            None => {
                if migrate {
                    self.load_legacy_state();
                    self.scene.key = Some(NO_SCENE.into());
                    self.save_scene(true);
                } else {
                    self.open_scene(NO_SCENE, None);
                }
            }
        }
    }

    /// The shown splat scene has loaded and been hashed: use (or start) its file.
    pub fn scene_loaded(&mut self, path: &Path, hash: &str) {
        let key = key_for(hash);
        let mut source = Source::stat(path).unwrap_or_default();
        source.sha256 = hash.to_string();
        if self.scene.key.as_deref() == Some(key.as_str()) {
            if self.scene.source.as_ref() != Some(&source) {
                self.scene.source = Some(source);
                self.rostrums.dirty = true;
                self.save_scene(true);
            }
            return;
        }
        let provisional = self.scene.key.is_none();
        if !provisional {
            self.save_scene(true);
        }
        self.open_scene(&key, Some((source, provisional)));
    }

    /// No splat scene any more (config changed): switch to `no-scene.toml`.
    pub fn scene_cleared(&mut self) {
        if self.scene.key.as_deref() == Some(NO_SCENE) {
            return;
        }
        if self.scene.key.is_some() {
            self.save_scene(true);
        }
        self.open_scene(NO_SCENE, None);
    }

    /// Make `key` the scene file: read it, or create it. `fresh`: the source to record
    /// when the scene was just hashed, and whether the in-memory state belongs to it
    /// (startup, before the hash was known) rather than to the previous scene.
    fn open_scene(&mut self, key: &str, fresh: Option<(Source, bool)>) {
        let existing = self
            .scene
            .path_for(key)
            .and_then(|p| p.exists().then_some(p));
        let keep_memory = fresh.as_ref().is_some_and(|(_, provisional)| *provisional);
        self.scene.key = Some(key.to_string());
        self.scene.last_text = None;
        match existing.as_deref().map(SceneStore::read) {
            Some(Some((file, text))) => {
                tracing::info!(
                    scene = key,
                    rostrums = file.rostrums.len(),
                    panels = file.panels.len(),
                    "scene file opened"
                );
                self.scene.placement = file.placement.unwrap_or_default();
                self.scene.source = fresh.map(|(s, _)| s).or(file.source);
                self.scene.last_text = Some(text);
                self.scene.broken = false;
                self.scene.migrating = false;
                self.rostrums.set_entries(
                    &file.rostrums,
                    &self.config.seeds,
                    self.config.default_layout,
                );
                self.panel_store = PanelStore::from_entries(&file.panels);
                self.reclaim_windows();
            }
            Some(None) => {
                // Malformed: show the scene with defaults, don't overwrite the file.
                self.scene.broken = true;
                self.scene.placement = self.config.seed_placement();
                self.scene.source = fresh.map(|(s, _)| s);
            }
            None => {
                tracing::info!(scene = key, "new scene file");
                if !keep_memory {
                    self.rostrums
                        .set_entries(&[], &self.config.seeds, self.config.default_layout);
                    self.panel_store = PanelStore::default();
                    self.reclaim_windows();
                    if key != NO_SCENE {
                        self.scene.placement = self.config.seed_placement();
                    }
                }
                self.scene.broken = false;
                self.scene.source = fresh.map(|(s, _)| s);
                self.rostrums.dirty = true;
                self.save_scene(true);
            }
        }
        self.scene_dirty = true;
    }

    /// The pre-scene-file rostrums and panels, into memory (the first scene file written
    /// takes them over).
    fn load_legacy_state(&mut self) {
        let rostrums = crate::rostrum::Rostrums::read_legacy();
        let panels = PanelStore::read_legacy();
        if rostrums.is_empty() && panels.is_empty() {
            return;
        }
        tracing::info!(
            rostrums = rostrums.len(),
            panels = panels.len(),
            "migrating saved state into the scene file"
        );
        self.rostrums
            .set_entries(&rostrums, &self.config.seeds, self.config.default_layout);
        self.panel_store = PanelStore::from_entries(&panels);
        self.rostrums.dirty = true;
        self.scene.migrating = true;
    }

    /// Windows already open take the new scene's saved panels (or are placed afresh by
    /// their layout): `apply_rules` claims them again on the next layout pass.
    fn reclaim_windows(&mut self) {
        self.panel_entries.clear();
        self.placements.clear();
        self.ruled.clear();
        self.replace.extend(self.panels.iter().cloned());
        for window in self.panels.clone() {
            if self.panel_factors.remove(&window).is_some() {
                self.apply_window_size(&window);
            }
        }
    }

    /// Write the scene file if rostrums or panels changed (panels at most once a second
    /// unless `force`). Nothing is written while the scene's hash isn't known.
    pub fn save_scene(&mut self, force: bool) {
        if self.scene.key.is_none() || self.scene.dir.is_none() {
            return;
        }
        let panels_due = self.panel_store.due(force);
        if !(panels_due || self.rostrums.dirty) {
            return;
        }
        self.rostrums.dirty = false;
        let (rostrums, panels) = (self.rostrums.entries(), self.panel_store.entries());
        self.scene.write(rostrums, panels);
    }

    /// The scene file changed on disk: apply hand edits to `[placement]` (and
    /// `[[rostrum]]`) live. Our own writes are recognized and ignored.
    pub fn reload_scene_file(&mut self) {
        let Some(path) = self.scene.file() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        if self.scene.last_text.as_deref() == Some(text.as_str()) {
            return;
        }
        let Some((file, text)) = SceneStore::read(&path) else {
            self.scene.broken = true;
            return; // logged; keep what's shown
        };
        self.scene.broken = false;
        self.scene.last_text = Some(text);
        self.scene.placement = file.placement.unwrap_or_default();
        if file.rostrums != self.rostrums.entries() {
            self.rostrums.set_entries(
                &file.rostrums,
                &self.config.seeds,
                self.config.default_layout,
            );
        }
        if file.panels != self.panel_store.entries() {
            tracing::info!("[[panel]] edits apply when the scene is next opened");
        }
        tracing::info!(file = %path.display(), "scene file reloaded");
        self.scene_dirty = true;
    }

    /// Watch `scenes/` for hand edits of the shown scene's file.
    pub fn watch_scenes(
        &mut self,
        handle: &smithay::reexports::calloop::LoopHandle<'static, Self>,
    ) {
        use notify::Watcher;
        use smithay::reexports::calloop::channel::{Event, channel};
        let Some(dir) = self.scene.dir.clone() else {
            return;
        };
        if let Err(err) = std::fs::create_dir_all(&dir) {
            tracing::warn!(?err, ?dir, "scenes directory unavailable; not watching");
            return;
        }
        let (tx, rx) = channel::<PathBuf>();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && !event.kind.is_access()
            {
                for p in event.paths {
                    if p.extension().is_some_and(|e| e == "toml") {
                        let _ = tx.send(p);
                    }
                }
            }
        });
        let mut watcher = match watcher {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(?err, "scenes watcher unavailable");
                return;
            }
        };
        if let Err(err) = watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
            tracing::warn!(?err, ?dir, "cannot watch the scenes directory");
            return;
        }
        let res = handle.insert_source(rx, |event, _, state| {
            if let Event::Msg(path) = event
                && state.scene.file().as_deref() == Some(path.as_path())
            {
                state.reload_scene_file();
            }
        });
        if let Err(err) = res {
            tracing::warn!(?err, "scenes watcher not registered");
            return;
        }
        self.scenes_watcher = Some(watcher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_file_round_trips() {
        let file = SceneFile {
            source: Some(Source {
                path: "/s/a.splat".into(),
                size: 3,
                modified: 4,
                sha256: "ab".repeat(32),
            }),
            placement: Some(SplatConfig {
                scale: 0.5,
                ..Default::default()
            }),
            rostrums: vec![RostrumEntry {
                number: 2,
                position: [1.0, 1.6, -2.0],
                yaw: 0.5,
                pitch: 0.0,
                layout: Some("tile".into()),
                radius: Some(2.5),
            }],
            panels: vec![PanelEntry {
                app_id: "foot".into(),
                title: "foot".into(),
                rostrum: 1,
                size: [1.0, 1.4],
                free: Some([0.3, 1.55, -1.6, 0.0, 0.0, 0.0, 1.0]),
                tile: Some([0.2, -0.1]),
                row: Some(2),
            }],
        };
        let text = toml::to_string(&file).unwrap();
        let back: SceneFile = toml::from_str(&text).unwrap();
        assert_eq!(back.source, file.source);
        assert_eq!(back.placement, file.placement);
        assert_eq!(back.rostrums, file.rostrums);
        assert_eq!(back.panels, file.panels);
    }

    #[test]
    fn key_is_a_hash_prefix() {
        assert_eq!(key_for(&"a25d664f".repeat(8)), "a25d664fa25d664f");
    }
}
