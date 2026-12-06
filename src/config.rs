//! User configuration (plan §2.6): `$XDG_CONFIG_HOME/wayr/config.toml`, hot-reloaded.
//!
//! Every section and key is optional; a missing file means the defaults below (the
//! built-in behavior). The compositor never writes this file. An invalid file is reported
//! and the previous configuration stays in effect. See `docs/config.example.toml`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use smithay::input::keyboard::{Keysym, ModifiersState, xkb};

use crate::scene::layout::LayoutKind;

// --- File format --------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigFile {
    pub camera: CameraConfig,
    pub environment: EnvironmentConfig,
    pub panels: PanelConfig,
    pub colors: ColorConfig,
    pub commands: CommandConfig,
    pub rostrum: Vec<RostrumSeed>,
    pub rule: Vec<Rule>,
    pub bindings: BindingsConfig,
    pub drm: DrmConfig,
    pub output: OutputConfig,
    pub startup: StartupConfig,
    pub input: InputConfig,
    pub xwayland: XwaylandConfig,
}

/// X11 apps through xwayland-satellite.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct XwaylandConfig {
    /// Unset: on when the binary is found.
    pub enable: Option<bool>,
    /// The binary: a name looked up on PATH, or a path.
    pub path: String,
}

impl Default for XwaylandConfig {
    fn default() -> Self {
        Self {
            enable: None,
            path: "xwayland-satellite".into(),
        }
    }
}

/// Programs started once, when the compositor is up (not again on config reload).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StartupConfig {
    /// Shell commands, run in order with WAYLAND_DISPLAY set (e.g. "waybar", "mako").
    pub exec: Vec<String>,
}

/// Keyboard and pointer devices.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct InputConfig {
    pub keyboard: KeyboardConfig,
    /// Touchpads (libinput devices with tap support; standalone backend only).
    pub touchpad: PointerConfig,
    /// Mice and other pointers (standalone backend only).
    pub mouse: PointerConfig,
}

/// XKB keymap and key repeat. Unset XKB fields fall back to `XKB_DEFAULT_*`, then to
/// xkbcommon's defaults (us).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct KeyboardConfig {
    pub layout: Option<String>,
    pub variant: Option<String>,
    pub options: Option<String>,
    pub model: Option<String>,
    pub rules: Option<String>,
    /// Repeats per second (0 disables repeat).
    pub repeat_rate: i32,
    /// Milliseconds before a held key starts repeating.
    pub repeat_delay: i32,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            layout: None,
            variant: None,
            options: None,
            model: None,
            rules: None,
            repeat_rate: 25,
            repeat_delay: 200,
        }
    }
}

impl KeyboardConfig {
    /// The keymap names for xkbcommon (empty = its environment/default lookup).
    pub fn xkb(&self) -> smithay::input::keyboard::XkbConfig<'_> {
        smithay::input::keyboard::XkbConfig {
            rules: self.rules.as_deref().unwrap_or(""),
            model: self.model.as_deref().unwrap_or(""),
            layout: self.layout.as_deref().unwrap_or(""),
            variant: self.variant.as_deref().unwrap_or(""),
            options: self.options.clone(),
        }
    }
}

/// libinput settings; unset fields keep the device's default.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PointerConfig {
    /// Tap to click (touchpads).
    pub tap: Option<bool>,
    pub natural_scroll: Option<bool>,
    /// "flat" or "adaptive".
    pub accel_profile: Option<String>,
    /// -1.0 (slowest) to 1.0.
    pub accel_speed: Option<f64>,
    pub left_handed: Option<bool>,
    /// Disable a touchpad while typing.
    pub disable_while_typing: Option<bool>,
}

/// The output as clients see it.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    /// Clients render this much bigger (HiDPI-style): windows get the output size divided
    /// by it and draw at that density. Fractional values work for clients that support
    /// wp_fractional_scale (others draw at the next integer and are scaled down).
    pub scale: f64,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

/// Standalone backend choices (`--drm-device` / `--drm-connector` / `--drm-mode` override these).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DrmConfig {
    /// GPU device, e.g. "/dev/dri/card1". Default: the GPU driving a connected monitor.
    pub device: Option<String>,
    /// Connector name, e.g. "HDMI-A-1" or "DP-2". Default: the first connected one.
    pub connector: Option<String>,
    /// "WxH" or "WxH@Hz", e.g. "3840x2160@60". Default: the monitor's preferred mode.
    pub mode: Option<String>,
    /// Offer explicit sync (linux-drm-syncobj-v1) to clients, if the GPU supports it.
    /// Read at startup. Off by default while it's being tested.
    pub explicit_sync: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CameraConfig {
    /// Vertical field of view, degrees.
    pub fov_y: f32,
    /// Meters per second.
    pub move_speed: f32,
    /// Speed factor while Shift (the `fast` key) is held.
    pub fast_multiplier: f32,
    /// Degrees per mouse count.
    pub look_sensitivity: f32,
    /// No camera flights or panel tweens: rostrum jumps, the 2D handoff and reflows
    /// happen at once (for people prone to motion sickness).
    pub reduced_motion: bool,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            fov_y: 70.0,
            move_speed: 1.5,
            fast_multiplier: 3.0,
            look_sensitivity: 0.12,
            reduced_motion: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EnvironmentConfig {
    /// Equirectangular image; `~` is expanded. Read at startup (WAYR_PANORAMA overrides).
    pub panorama: Option<String>,
    /// A downloaded scene (`wayr-fetch-scenes`, in `$XDG_DATA_HOME/wayr/scenes/<name>/`),
    /// shown when `[environment.splat]` has no `path`. "none" turns it off.
    pub scene: String,
    /// Your own Gaussian splat scene, drawn instead of the panorama (WAYR_SPLAT overrides
    /// the path). Its placement lives in the scene's file (`scenes/<hash>.toml` next to
    /// this config); placement keys here only seed that file the first time.
    pub splat: Option<SplatConfig>,
}

impl Default for EnvironmentConfig {
    fn default() -> Self {
        Self {
            panorama: None,
            scene: DEFAULT_SCENE.to_string(),
            splat: None,
        }
    }
}

/// The scene `scripts/fetch-scenes.sh` downloads by default.
pub const DEFAULT_SCENE: &str = "haussmann";

/// `$XDG_DATA_HOME/wayr/scenes` (default `~/.local/share/wayr/scenes`).
pub fn scenes_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("wayr/scenes"))
}

/// The placement shipped with a downloaded scene: `<scenes_dir>/<name>/scene.toml`, which
/// has the keys of `[environment.splat]`; a relative `path` is relative to the scene's
/// directory (default `scene.splat`), and is returned absolute.
fn shipped_scene(name: &str) -> Option<SplatConfig> {
    if name.is_empty() || name == "none" {
        return None;
    }
    let dir = scenes_dir()?.join(name);
    let file = dir.join("scene.toml");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(err) => {
            if err.kind() == std::io::ErrorKind::NotFound {
                tracing::info!(
                    scene = name,
                    "scene not downloaded (run wayr-fetch-scenes); using the test environment"
                );
            } else {
                tracing::warn!(file = %file.display(), %err, "can't read the scene");
            }
            return None;
        }
    };
    let mut splat: SplatConfig = match toml::from_str(&text) {
        Ok(splat) => splat,
        Err(err) => {
            tracing::warn!(file = %file.display(), %err, "bad scene placement");
            return None;
        }
    };
    let path = splat.path.as_deref().unwrap_or("scene.splat");
    splat.path = Some(dir.join(path).to_string_lossy().into_owned());
    Some(splat)
}

/// Placement of a splat scene in the world. Captures come in arbitrary units and
/// orientation: `up` levels the scene, `origin` picks the scene point that lands on
/// `position`, then `yaw` turns it and `scale` converts its units to meters.
/// Everything but `path` applies live; a new `path` loads in the background.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct SplatConfig {
    /// `.ply` (3DGS training output) or `.splat`; `~` is expanded. Only in the config;
    /// a scene file's `[placement]` has no path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// World position (meters) of `origin`.
    pub position: [f32; 3],
    /// The scene point (scene units) placed at `position`.
    pub origin: [f32; 3],
    /// The scene's up direction (scene units). 3DGS/COLMAP captures are usually -Y.
    pub up: [f32; 3],
    /// Degrees about world +Y, after leveling.
    pub yaw: f32,
    /// Meters per scene unit.
    pub scale: f32,
    /// Also draw the panorama behind the splats (else black).
    pub backdrop: bool,
    /// Splats nearer than a panel hide it (the Insert-mode panel stays clear); else
    /// splats are a background behind every panel.
    pub occlude_panels: bool,
}

impl Default for SplatConfig {
    fn default() -> Self {
        Self {
            path: None,
            position: [0.0; 3],
            origin: [0.0; 3],
            up: [0.0, -1.0, 0.0],
            yaw: 0.0,
            scale: 1.0,
            backdrop: false,
            occlude_panels: true,
        }
    }
}

impl SplatConfig {
    /// Scene -> world.
    pub fn model(&self) -> glam::Mat4 {
        use glam::{Mat4, Quat, Vec3};
        let up = Vec3::from(self.up).try_normalize().unwrap_or(Vec3::Y);
        // Leveling: up -> +Y. For an upside-down scene (up = -Y), turn about X so the
        // scene's +Z (COLMAP's forward) ends up at -Z (our forward).
        let level = if up.dot(Vec3::Y) < -0.9999 {
            Quat::from_rotation_x(std::f32::consts::PI)
        } else {
            Quat::from_rotation_arc(up, Vec3::Y)
        };
        let rotation = Quat::from_rotation_y(self.yaw.to_radians()) * level;
        Mat4::from_translation(Vec3::from(self.position))
            * Mat4::from_quat(rotation)
            * Mat4::from_scale(Vec3::splat(self.scale.max(1e-6)))
            * Mat4::from_translation(-Vec3::from(self.origin))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PanelConfig {
    /// Height of a window panel, meters (width follows the usable area's aspect).
    pub height_m: f32,
    /// Distance of panels from the rostrum point (row/tile) or the camera (free).
    pub radius_m: f32,
    /// Gap between neighboring panels.
    pub gap_m: f32,
    /// Layout of rostrums that haven't chosen one: "free", "tile" or "row".
    pub default_layout: String,
}

impl Default for PanelConfig {
    fn default() -> Self {
        Self {
            height_m: 0.9,
            radius_m: 1.4,
            gap_m: 0.08,
            default_layout: "free".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ColorConfig {
    pub focus: String,
    pub aim: String,
    pub insert: String,
    pub border_width_px: f32,
}

impl Default for ColorConfig {
    fn default() -> Self {
        Self {
            focus: "#ff8c00".into(),
            aim: "#ffe61a".into(),
            insert: "#338cff".into(),
            border_width_px: 2.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct CommandConfig {
    /// Default: `$TERMINAL`, else `foot`.
    pub terminal: Option<String>,
    /// Default: `$WAYR_LAUNCHER`, else `rofi -show drun`.
    pub launcher: Option<String>,
}

/// A rostrum pose to start with (a rostrum bound at runtime overrides it).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RostrumSeed {
    /// 1–10 (key 0 is rostrum 10).
    pub number: usize,
    pub position: [f32; 3],
    /// Degrees; 0 looks down -Z, positive turns left.
    #[serde(default)]
    pub yaw: f32,
    /// Degrees; positive looks up.
    #[serde(default)]
    pub pitch: f32,
    pub layout: Option<String>,
}

/// Send matching windows to a rostrum when they open.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub rostrum: usize,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BindingsConfig {
    /// Merged over the defaults: same combo replaces, action "none" unbinds.
    pub navigate: BTreeMap<String, String>,
    pub insert: BTreeMap<String, String>,
    pub desktop2d: BTreeMap<String, String>,
    pub movement: MovementConfig,
}

/// Movement keys are physical positions, named as on a US keyboard.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MovementConfig {
    pub forward: Vec<String>,
    pub back: Vec<String>,
    pub left: Vec<String>,
    pub right: Vec<String>,
    pub up: Vec<String>,
    pub down: Vec<String>,
    pub fast: Vec<String>,
}

impl Default for MovementConfig {
    fn default() -> Self {
        let v = |keys: &[&str]| keys.iter().map(|k| k.to_string()).collect();
        Self {
            forward: v(&["w", "up"]),
            back: v(&["s", "down"]),
            left: v(&["a", "left"]),
            right: v(&["d", "right"]),
            up: v(&["e"]),
            down: v(&["q"]),
            fast: v(&["shift"]),
        }
    }
}

const DEFAULT_NAVIGATE: &[(&str, &str)] = &[
    ("I", "insert"),
    ("Escape", "release-pointer"),
    ("Alt+F", "toggle-2d"),
    ("Ctrl+{digit}", "rostrum-go"),
    ("Ctrl+Shift+{digit}", "rostrum-bind"),
    ("Ctrl+L", "layout-cycle"),
    ("Alt+Backslash", "terminal"),
    ("Alt+Return", "launcher"),
    ("Alt+BackSpace", "close"),
    ("Ctrl+Shift+R", "reset-workspace"),
    ("Tab", "focus-next"),
    ("Shift+Tab", "focus-prev"),
];
const DEFAULT_INSERT: &[(&str, &str)] = &[
    ("Alt+I", "navigate"),
    ("Alt+F", "toggle-2d"),
    ("Alt+Tab", "focus-next"),
    ("Alt+Shift+Tab", "focus-prev"),
];
const DEFAULT_DESKTOP2D: &[(&str, &str)] = &[
    ("Alt+F", "toggle-2d"),
    ("Alt+Tab", "focus-next"),
    ("Alt+Shift+Tab", "focus-prev"),
];

// --- Resolved form ------------------------------------------------------------------

/// The configuration in the form the compositor uses.
#[derive(Debug, Clone)]
pub struct Config {
    pub file: ConfigFile,
    pub default_layout: LayoutKind,
    pub focus: [f32; 4],
    pub aim: [f32; 4],
    pub insert: [f32; 4],
    pub bindings: Bindings,
    pub seeds: Vec<(usize, crate::rostrum::Pose, Option<LayoutKind>)>,
    pub rules: Vec<Rule>,
    /// `[output] scale`, snapped to 1/120.
    pub output_scale: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self::resolve(ConfigFile::default()).expect("built-in defaults are valid")
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("wayr/config.toml"))
    }

    /// Read and validate `path`. A missing file is the defaults.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        let file: ConfigFile = toml::from_str(&text).map_err(|e| e.to_string())?;
        Self::resolve(file)
    }

    fn resolve(file: ConfigFile) -> Result<Self, String> {
        let layout = |name: &str| {
            LayoutKind::from_name(name)
                .ok_or_else(|| format!("unknown layout {name:?} (free, tile, row)"))
        };
        let mut seeds = Vec::new();
        for r in &file.rostrum {
            if !(1..=10).contains(&r.number) {
                return Err(format!("rostrum number {} is not 1–10", r.number));
            }
            let pose = crate::rostrum::Pose {
                position: glam::Vec3::from(r.position),
                yaw: r.yaw.to_radians(),
                pitch: r.pitch.to_radians(),
            };
            let kind = r.layout.as_deref().map(layout).transpose()?;
            seeds.push((r.number - 1, pose, kind));
        }
        for rule in &file.rule {
            if !(1..=10).contains(&rule.rostrum) {
                return Err(format!("rule rostrum {} is not 1–10", rule.rostrum));
            }
            if rule.app_id.is_none() && rule.title.is_none() {
                return Err("a rule needs app_id or title".into());
            }
        }
        for (name, p) in [
            ("touchpad", &file.input.touchpad),
            ("mouse", &file.input.mouse),
        ] {
            if let Some(profile) = &p.accel_profile
                && !matches!(profile.as_str(), "flat" | "adaptive")
            {
                return Err(format!(
                    "[input.{name}] accel_profile {profile:?} (flat, adaptive)"
                ));
            }
            if let Some(speed) = p.accel_speed
                && !(-1.0..=1.0).contains(&speed)
            {
                return Err(format!("[input.{name}] accel_speed {speed} is not -1–1"));
            }
        }
        let kb = &file.input.keyboard;
        if kb.repeat_rate < 0 || kb.repeat_delay < 0 {
            return Err("[input.keyboard] repeat_rate and repeat_delay can't be negative".into());
        }
        let scale = file.output.scale;
        if !(0.5..=4.0).contains(&scale) {
            return Err(format!("output scale {scale} is not 0.5–4"));
        }
        Ok(Self {
            // wp_fractional_scale speaks 120ths.
            output_scale: (scale * 120.0).round() / 120.0,
            default_layout: layout(&file.panels.default_layout)?,
            focus: parse_color(&file.colors.focus)?,
            aim: parse_color(&file.colors.aim)?,
            insert: parse_color(&file.colors.insert)?,
            bindings: Bindings::resolve(&file.bindings)?,
            rules: file.rule.clone(),
            seeds,
            file,
        })
    }

    pub fn terminal(&self) -> String {
        self.file
            .commands
            .terminal
            .clone()
            .or_else(|| std::env::var("TERMINAL").ok())
            .unwrap_or_else(|| "foot".into())
    }

    pub fn launcher(&self) -> String {
        self.file
            .commands
            .launcher
            .clone()
            .or_else(|| std::env::var("WAYR_LAUNCHER").ok())
            .unwrap_or_else(|| "rofi -show drun".into())
    }

    /// The rostrum (slot index) a rule sends this window to.
    pub fn rule_for(&self, app_id: &str, title: &str) -> Option<usize> {
        self.rules
            .iter()
            .find(|r| {
                r.app_id.as_deref().is_none_or(|a| a == app_id)
                    && r.title.as_deref().is_none_or(|t| title.contains(t))
            })
            .map(|r| r.rostrum - 1)
    }

    pub fn panorama(&self) -> Option<PathBuf> {
        expand_tilde(self.file.environment.panorama.as_deref()?)
    }

    /// The splat scene to show: `WAYR_SPLAT`, else `[environment.splat] path`, else the
    /// downloaded scene named by `[environment] scene` (if it is there).
    pub fn splat_path(&self) -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("WAYR_SPLAT") {
            return Some(PathBuf::from(p));
        }
        if let Some(path) = self
            .file
            .environment
            .splat
            .as_ref()
            .and_then(|s| s.path.as_deref())
        {
            return expand_tilde(path);
        }
        shipped_scene(&self.file.environment.scene)
            .and_then(|s| s.path)
            .map(PathBuf::from)
    }

    /// The placement a scene file starts with, the first time a scene is shown: the
    /// placement keys of `[environment.splat]` if it sets a path, else the placement
    /// shipped with the downloaded scene, else the defaults. Path not included.
    pub fn seed_placement(&self) -> SplatConfig {
        let splat = &self.file.environment.splat;
        let seed = match splat.as_ref().filter(|s| s.path.is_some()) {
            Some(s) => s.clone(),
            None => shipped_scene(&self.file.environment.scene)
                .or_else(|| splat.clone())
                .unwrap_or_default(),
        };
        SplatConfig { path: None, ..seed }
    }
}

fn expand_tilde(p: &str) -> Option<PathBuf> {
    Some(match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(p),
    })
}

/// "#rrggbb" or "#rrggbbaa".
fn parse_color(s: &str) -> Result<[f32; 4], String> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    let byte = |i: usize| {
        u8::from_str_radix(hex.get(i..i + 2).unwrap_or("x"), 16)
            .map(|b| b as f32 / 255.0)
            .map_err(|_| format!("bad color {s:?} (use #rrggbb or #rrggbbaa)"))
    };
    match hex.len() {
        6 => Ok([byte(0)?, byte(2)?, byte(4)?, 1.0]),
        8 => Ok([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => Err(format!("bad color {s:?} (use #rrggbb or #rrggbbaa)")),
    }
}

// --- Bindings -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

impl From<&ModifiersState> for Mods {
    fn from(m: &ModifiersState) -> Self {
        Self {
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            logo: m.logo,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyMatch {
    /// The key's unshifted (level 1) Latin keysym, so `Ctrl+Shift+L` still names `l`.
    Sym(Keysym),
    /// Any digit key by position (rostrum keys work on every layout); 0 is rostrum 10.
    Digit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Combo {
    pub mods: Mods,
    pub key: KeyMatch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    EnterInsert,
    LeaveInsert,
    ReleasePointer,
    Toggle2D,
    RostrumGo,
    RostrumBind,
    LayoutCycle,
    Terminal,
    Launcher,
    CloseAimed,
    ResetWorkspace,
    FocusNext,
    FocusPrev,
    Exec(String),
}

impl Action {
    fn parse(s: &str) -> Result<Option<Self>, String> {
        if let Some(cmd) = s.strip_prefix("exec ") {
            return Ok(Some(Self::Exec(cmd.trim().to_string())));
        }
        Ok(Some(match s {
            "none" => return Ok(None),
            "insert" => Self::EnterInsert,
            "navigate" => Self::LeaveInsert,
            "release-pointer" => Self::ReleasePointer,
            "toggle-2d" => Self::Toggle2D,
            "rostrum-go" => Self::RostrumGo,
            "rostrum-bind" => Self::RostrumBind,
            "layout-cycle" => Self::LayoutCycle,
            "terminal" => Self::Terminal,
            "launcher" => Self::Launcher,
            "close" => Self::CloseAimed,
            "reset-workspace" => Self::ResetWorkspace,
            "focus-next" => Self::FocusNext,
            "focus-prev" => Self::FocusPrev,
            other => return Err(format!("unknown action {other:?}")),
        }))
    }

    fn needs_digit(&self) -> bool {
        matches!(self, Self::RostrumGo | Self::RostrumBind)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Movement {
    pub forward: Vec<u32>,
    pub back: Vec<u32>,
    pub left: Vec<u32>,
    pub right: Vec<u32>,
    pub up: Vec<u32>,
    pub down: Vec<u32>,
    pub fast: Vec<u32>,
}

impl Movement {
    pub fn contains(&self, code: u32) -> bool {
        [
            &self.forward,
            &self.back,
            &self.left,
            &self.right,
            &self.up,
            &self.down,
            &self.fast,
        ]
        .iter()
        .any(|keys| keys.contains(&code))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Bindings {
    pub navigate: Vec<(Combo, Action)>,
    pub insert: Vec<(Combo, Action)>,
    pub desktop2d: Vec<(Combo, Action)>,
    pub movement: Movement,
}

impl Bindings {
    fn resolve(cfg: &BindingsConfig) -> Result<Self, String> {
        let table = |defaults: &[(&str, &str)], user: &BTreeMap<String, String>, mode: &str| {
            let mut out: Vec<(Combo, Action)> = Vec::new();
            let entries = defaults
                .iter()
                .map(|(k, a)| (k.to_string(), a.to_string()))
                .chain(user.iter().map(|(k, a)| (k.clone(), a.clone())));
            for (combo_str, action_str) in entries {
                let combo = parse_combo(&combo_str)
                    .map_err(|e| format!("[bindings.{mode}] {combo_str:?}: {e}"))?;
                let action = Action::parse(&action_str)
                    .map_err(|e| format!("[bindings.{mode}] {combo_str:?}: {e}"))?;
                out.retain(|(c, _)| *c != combo);
                if let Some(action) = action {
                    if action.needs_digit() != (combo.key == KeyMatch::Digit) {
                        return Err(format!(
                            "[bindings.{mode}] {combo_str:?}: rostrum-go/rostrum-bind go with {{digit}}, and only they do"
                        ));
                    }
                    out.push((combo, action));
                }
            }
            Ok::<_, String>(out)
        };
        let keys = |names: &[String]| {
            names
                .iter()
                .map(|n| {
                    evdev_code(n).ok_or_else(|| format!("[bindings.movement] unknown key {n:?}"))
                })
                .collect::<Result<Vec<u32>, String>>()
        };
        let m = &cfg.movement;
        Ok(Self {
            navigate: table(DEFAULT_NAVIGATE, &cfg.navigate, "navigate")?,
            insert: table(DEFAULT_INSERT, &cfg.insert, "insert")?,
            desktop2d: table(DEFAULT_DESKTOP2D, &cfg.desktop2d, "desktop2d")?,
            movement: Movement {
                forward: keys(&m.forward)?,
                back: keys(&m.back)?,
                left: keys(&m.left)?,
                right: keys(&m.right)?,
                up: keys(&m.up)?,
                down: keys(&m.down)?,
                fast: keys(&m.fast)?,
            },
        })
    }

    /// The action bound to this key in `table`, with the rostrum slot for digit bindings.
    pub fn lookup(
        table: &[(Combo, Action)],
        code: u32,
        sym: Option<Keysym>,
        mods: Mods,
    ) -> Option<(Action, Option<usize>)> {
        let digit = crate::rostrum::slot_for_key(code);
        table.iter().find_map(|(combo, action)| {
            if combo.mods != mods {
                return None;
            }
            match combo.key {
                KeyMatch::Digit => digit.map(|slot| (action.clone(), Some(slot))),
                KeyMatch::Sym(want) => (sym == Some(want)).then(|| (action.clone(), None)),
            }
        })
    }
}

/// "Ctrl+Shift+L", "Alt+Return", "Super+{digit}", "Escape".
fn parse_combo(s: &str) -> Result<Combo, String> {
    let parts: Vec<&str> = s.split('+').map(str::trim).collect();
    let (key, mods_str) = parts.split_last().ok_or("empty")?;
    let mut mods = Mods::default();
    for m in mods_str {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "shift" => mods.shift = true,
            "super" | "logo" | "mod4" => mods.logo = true,
            other => return Err(format!("unknown modifier {other:?}")),
        }
    }
    let key = if key.eq_ignore_ascii_case("{digit}") {
        KeyMatch::Digit
    } else {
        // Case-insensitive lookup prefers the lowercase symbol: "L" names the `l` key.
        let sym = xkb::keysym_from_name(key, xkb::KEYSYM_CASE_INSENSITIVE);
        if sym.raw() == 0 {
            return Err(format!("unknown key {key:?} (an xkb keysym name)"));
        }
        KeyMatch::Sym(sym)
    };
    Ok(Combo { mods, key })
}

/// evdev code of a key named as on a US keyboard (movement keys are positions).
pub fn evdev_code(name: &str) -> Option<u32> {
    const ROWS: [(&str, u32); 4] = [
        ("1234567890-=", 2),
        ("qwertyuiop[]", 16),
        ("asdfghjkl;'", 30),
        ("zxcvbnm,./", 44),
    ];
    let lower = name.to_ascii_lowercase();
    if lower.chars().count() == 1 {
        let c = lower.chars().next()?;
        return ROWS
            .iter()
            .find_map(|(row, start)| row.find(c).map(|i| start + i as u32));
    }
    Some(match lower.as_str() {
        "shift" | "shift_l" => 42,
        "shift_r" => 54,
        "ctrl" | "control_l" => 29,
        "control_r" => 97,
        "alt" | "alt_l" => 56,
        "alt_r" => 100,
        "space" => 57,
        "tab" => 15,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "down" => 108,
        "pageup" | "prior" => 104,
        "pagedown" | "next" => 109,
        "home" => 102,
        "end" => 107,
        _ => return None,
    })
}

// --- Hot reload ---------------------------------------------------------------------

impl crate::state::WayrState {
    /// Watch the config file's directory (editors replace files rather than writing them)
    /// and reload on any change to the file.
    pub fn watch_config(
        &mut self,
        handle: &smithay::reexports::calloop::LoopHandle<'static, Self>,
        path: PathBuf,
    ) {
        use notify::Watcher;
        use smithay::reexports::calloop::channel::{Event, channel};

        let Some(dir) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        if let Err(err) = std::fs::create_dir_all(&dir) {
            tracing::warn!(?err, ?dir, "config directory unavailable; not watching");
            return;
        }
        let (tx, rx) = channel::<()>();
        let file_name = path.file_name().map(|n| n.to_owned());
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res
                && event
                    .paths
                    .iter()
                    .any(|p| p.file_name() == file_name.as_deref())
                && !event.kind.is_access()
            {
                let _ = tx.send(());
            }
        });
        let mut watcher = match watcher {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(?err, "config watcher unavailable");
                return;
            }
        };
        if let Err(err) = watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
            tracing::warn!(?err, ?dir, "cannot watch the config directory");
            return;
        }
        let res = handle.insert_source(rx, move |event, _, state| {
            if let Event::Msg(()) = event {
                state.reload_config(&path);
            }
        });
        if let Err(err) = res {
            tracing::warn!(?err, "config watcher not registered");
            return;
        }
        tracing::info!(?dir, "watching config");
        self.config_watcher = Some(watcher);
    }

    pub fn reload_config(&mut self, path: &Path) {
        let config = match Config::load(path) {
            Ok(c) => c,
            Err(err) => {
                tracing::error!("config: {err}; keeping the previous config");
                return;
            }
        };
        self.camera.fov_y = config.file.camera.fov_y.to_radians();
        self.rostrums
            .apply_config(&config.seeds, config.default_layout);
        if config.file.environment.panorama != self.config.file.environment.panorama {
            tracing::info!("the panorama is read at startup; restart to change it");
        }
        let rescale = config.output_scale != self.config.output_scale;
        let input_changed = config.file.input != self.config.file.input;
        if config.file.xwayland != self.config.file.xwayland {
            tracing::info!("[xwayland] is read at startup; restart to change it");
        }
        if config.file.startup.exec != self.config.file.startup.exec {
            tracing::info!("[startup] runs once; restart to run the new list");
        }
        self.config = config;
        if input_changed {
            self.apply_keyboard_config();
            self.backend.apply_input_config(&self.config.file.input);
        }
        let splat_path = self.config.splat_path();
        if splat_path.is_none() {
            self.scene_cleared();
        }
        self.splats.set_path(splat_path);
        if rescale {
            self.apply_output_scale();
        }
        self.scene_dirty = true;
        tracing::info!("config reloaded");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_resolve() {
        let c = Config::default();
        assert_eq!(c.default_layout, LayoutKind::Free);
        assert_eq!(c.focus, parse_color("#ff8c00").unwrap());
        assert_eq!(c.bindings.navigate.len(), DEFAULT_NAVIGATE.len());
        assert_eq!(c.bindings.movement.forward, vec![17, 103]);
    }

    #[test]
    fn example_config_is_the_defaults() {
        let file: ConfigFile =
            toml::from_str(include_str!("../docs/config.example.toml")).expect("example parses");
        let example = Config::resolve(file).expect("example resolves");
        let defaults = Config::default();
        // Same bindings (order differs: user tables are sorted maps).
        let same = |a: &[(Combo, Action)], b: &[(Combo, Action)]| {
            a.len() == b.len() && a.iter().all(|x| b.contains(x))
        };
        let (e, d) = (&example.bindings, &defaults.bindings);
        assert!(same(&e.navigate, &d.navigate));
        assert!(same(&e.insert, &d.insert));
        assert!(same(&e.desktop2d, &d.desktop2d));
        assert_eq!(e.movement.forward, d.movement.forward);
        assert_eq!(example.focus, defaults.focus);
        assert_eq!(example.default_layout, defaults.default_layout);
    }

    #[test]
    fn empty_file_is_defaults() {
        let file: ConfigFile = toml::from_str("").unwrap();
        assert_eq!(file.camera.fov_y, 70.0);
    }

    #[test]
    fn user_bindings_merge_and_unbind() {
        let file: ConfigFile = toml::from_str(
            r#"
            [bindings.navigate]
            "Alt+F" = "none"
            "Super+Return" = "toggle-2d"
            "Alt+B" = "exec foot -e btop"
            [bindings.movement]
            forward = ["i"]
            "#,
        )
        .unwrap();
        let c = Config::resolve(file).unwrap();
        let nav = &c.bindings.navigate;
        let alt = Mods {
            alt: true,
            ..Default::default()
        };
        let f = Keysym::f;
        assert!(Bindings::lookup(nav, 33, Some(f), alt).is_none(), "unbound");
        let logo = Mods {
            logo: true,
            ..Default::default()
        };
        assert_eq!(
            Bindings::lookup(nav, 28, Some(Keysym::Return), logo).map(|a| a.0),
            Some(Action::Toggle2D)
        );
        assert_eq!(
            Bindings::lookup(nav, 48, Some(Keysym::b), alt).map(|a| a.0),
            Some(Action::Exec("foot -e btop".into()))
        );
        assert_eq!(c.bindings.movement.forward, vec![23]);
    }

    #[test]
    fn digit_bindings_report_the_slot() {
        let c = Config::default();
        let ctrl = Mods {
            ctrl: true,
            ..Default::default()
        };
        let ctrl_shift = Mods {
            shift: true,
            ..ctrl
        };
        assert_eq!(
            Bindings::lookup(&c.bindings.navigate, 11, None, ctrl),
            Some((Action::RostrumGo, Some(9)))
        );
        assert_eq!(
            Bindings::lookup(&c.bindings.navigate, 3, None, ctrl_shift),
            Some((Action::RostrumBind, Some(1)))
        );
    }

    #[test]
    fn errors_are_reported() {
        let bad = |s: &str| Config::resolve(toml::from_str(s).unwrap()).unwrap_err();
        assert!(bad("[panels]\ndefault_layout = \"grid\"").contains("unknown layout"));
        assert!(bad("[colors]\nfocus = \"orange\"").contains("bad color"));
        assert!(bad("[bindings.navigate]\n\"Hyper+X\" = \"close\"").contains("modifier"));
        assert!(bad("[bindings.navigate]\n\"Alt+X\" = \"rostrum-go\"").contains("{digit}"));
        assert!(
            toml::from_str::<ConfigFile>("[camera]\nfov = 80").is_err(),
            "typo"
        );
    }

    #[test]
    fn rules_match() {
        let file: ConfigFile = toml::from_str(
            "[[rule]]\napp_id = \"foot\"\nrostrum = 2\n[[rule]]\ntitle = \"btop\"\nrostrum = 10",
        )
        .unwrap();
        let c = Config::resolve(file).unwrap();
        assert_eq!(c.rule_for("foot", "x"), Some(1));
        assert_eq!(c.rule_for("other", "btop - 4%"), Some(9));
        assert_eq!(c.rule_for("other", "x"), None);
    }
}
