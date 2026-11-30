//! LightCraft as an editing host, next to Lightroom Classic.
//!
//! LightCraft (github.com/storytold/lightcraft) can be driven from outside in
//! two ways, and Retoucan speaks both:
//!
//! - **Live app**: `lightcraft --control 7980` opens a loopback JSON-lines
//!   channel (`{"id", "method", "params"}` → `{"id", "ok", "result"|"error"}`).
//!   Edits land in the open window and its library, with undo.
//! - **Headless**: `lightcraft-cli mcp --library DIR` serves the same command
//!   registry over MCP on stdio. Used to read (and train from) a library that
//!   isn't open in the app, and when the app isn't running.
//!
//! Unlike Lightroom, nothing needs installing: no plugin, no bridge folder.
//! Retoucan's style model keeps working in Lightroom's slider names; this
//! module maps them to LightCraft's develop settings and back.

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use crate::catalog::CatalogPhoto;
use crate::presets;

pub const DEFAULT_PORT: u16 = 7980;
/// Keyword and mask-name prefix that mark Retoucan's work, as in Lightroom.
pub const KEYWORD: &str = "Retoucan";
pub const ATTENTION: &str = "Retoucan: check these";

// ---------------------------------------------------------------------------
// Settings

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LightCraftConfig {
    /// Port of the running app's control channel (`lightcraft --control PORT`).
    pub port: u16,
    /// `lightcraft-cli`, for headless access. Found automatically when empty.
    pub cli: Option<String>,
    /// Library folder for headless use. LightCraft's default when empty.
    pub library: Option<String>,
}

impl Default for LightCraftConfig {
    fn default() -> Self {
        Self { port: DEFAULT_PORT, cli: None, library: None }
    }
}

/// LightCraft's default library folder (the desktop app's).
pub fn default_library() -> Option<PathBuf> {
    dirs::picture_dir().or_else(|| dirs::home_dir().map(|h| h.join("Pictures"))).map(|p| p.join("LightCraft Library"))
}

/// Is this path a LightCraft library (a folder with `catalog.snap` or `catalog.log`)?
pub fn is_library(path: &Path) -> bool {
    path.is_dir() && (path.join("catalog.snap").exists() || path.join("catalog.log").exists())
}

/// Where `lightcraft-cli` is: the configured path, next to us, on PATH, or
/// in the release packages' install folders.
pub fn find_cli(cfg: &LightCraftConfig) -> Option<PathBuf> {
    if let Some(c) = cfg.cli.as_deref().filter(|c| !c.trim().is_empty()) {
        return Some(PathBuf::from(c));
    }
    let exe = if cfg!(windows) { "lightcraft-cli.exe" } else { "lightcraft-cli" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(me) = std::env::current_exe() {
        if let Some(d) = me.parent() {
            candidates.push(d.join(exe));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join(exe)));
    }
    if cfg!(windows) {
        if let Some(d) = dirs::data_local_dir() {
            candidates.push(d.join("Programs/ArtCraft/LightCraft").join(exe));
        }
        candidates.push(PathBuf::from(r"C:\Program Files\ArtCraft\LightCraft").join(exe));
    } else {
        candidates.push(PathBuf::from("/usr/bin").join(exe));
        candidates.push(PathBuf::from("/usr/local/bin").join(exe));
        candidates.push(PathBuf::from("/Applications/LightCraft.app/Contents/MacOS").join(exe));
        if let Some(h) = dirs::home_dir() {
            candidates.push(h.join(".cargo/bin").join(exe));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

// ---------------------------------------------------------------------------
// Connections

/// A connection to LightCraft's command registry.
pub enum Conn {
    Live { reader: BufReader<TcpStream>, writer: TcpStream, next: u64 },
    Headless { child: Child, stdin: ChildStdin, stdout: BufReader<ChildStdout>, next: u64, library: Option<PathBuf> },
}

impl Conn {
    /// The running app, if it listens on `port`.
    pub fn live(port: u16) -> Result<Conn> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let s = TcpStream::connect_timeout(&addr, Duration::from_millis(600))
            .with_context(|| format!("LightCraft isn't listening on port {port}. Start it with `--control {port}`."))?;
        // Long commands (masks, presets on big raws) can take a while; the
        // app itself gives up after 60 s.
        s.set_read_timeout(Some(Duration::from_secs(90)))?;
        let writer = s.try_clone()?;
        Ok(Conn::Live { reader: BufReader::new(s), writer, next: 1 })
    }

    /// `lightcraft-cli mcp --library DIR`, private to this process.
    pub fn headless(cli: &Path, library: Option<&Path>) -> Result<Conn> {
        let mut cmd = Command::new(cli);
        cmd.arg("mcp");
        if let Some(l) = library {
            cmd.arg("--library").arg(l);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("starting {}", cli.display()))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?);
        let mut c = Conn::Headless { child, stdin, stdout, next: 1, library: library.map(Path::to_path_buf) };
        c.rpc("initialize", json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "retoucan", "version": env!("CARGO_PKG_VERSION") }
        }))?;
        if let Conn::Headless { stdin, .. } = &mut c {
            writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
            stdin.flush()?;
        }
        Ok(c)
    }

    pub fn is_live(&self) -> bool {
        matches!(self, Conn::Live { .. })
    }

    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        let Conn::Headless { stdin, stdout, next, .. } = self else { bail!("not an MCP connection") };
        let id = *next;
        *next += 1;
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        stdin.flush()?;
        loop {
            let mut line = String::new();
            if stdout.read_line(&mut line)? == 0 {
                bail!("lightcraft-cli stopped (is the library open in the LightCraft app? Then start the app with --control)");
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // a notification or log line
            }
            if let Some(e) = v.get("error") {
                bail!("{}", e.get("message").and_then(Value::as_str).unwrap_or("MCP error"));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Run one LightCraft command (`photo.rate`, `develop.merge`, …).
    pub fn exec(&mut self, command: &str, params: Value) -> Result<Value> {
        match self {
            Conn::Live { reader, writer, next } => {
                let id = *next;
                *next += 1;
                let req = json!({"id": id, "method": "engine.execute", "params": {"command": command, "params": params}});
                writeln!(writer, "{req}")?;
                writer.flush()?;
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 {
                    bail!("LightCraft closed the connection");
                }
                let v: Value = serde_json::from_str(&line).context("LightCraft sent an unreadable reply")?;
                if v.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(v.get("result").cloned().unwrap_or(Value::Null))
                } else {
                    bail!("{command}: {}", v.get("error").and_then(Value::as_str).unwrap_or("failed"))
                }
            }
            Conn::Headless { .. } => {
                let r = self.rpc("tools/call", json!({"name": "command_run", "arguments": {"id": command, "params": params}}))?;
                let text = r
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|c| c.iter().find_map(|x| x.get("text").and_then(Value::as_str)))
                    .unwrap_or("null")
                    .to_string();
                if r.get("isError").and_then(Value::as_bool) == Some(true) {
                    bail!("{command}: {text}");
                }
                Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
            }
        }
    }

    /// A UI-level request on the live app (`ui.inspect`, …).
    pub fn ui(&mut self, method: &str, params: Value) -> Result<Value> {
        let Conn::Live { reader, writer, next } = self else { bail!("{method} needs the LightCraft app") };
        let id = *next;
        *next += 1;
        writeln!(writer, "{}", json!({"id": id, "method": method, "params": params}))?;
        writer.flush()?;
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let v: Value = serde_json::from_str(&line)?;
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(Value::Null))
        } else {
            bail!("{method}: {}", v.get("error").and_then(Value::as_str).unwrap_or("failed"))
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let Conn::Headless { child, .. } = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The running app if it's there, else a headless session on `library`
/// (or the configured / default library).
pub fn connect(cfg: &LightCraftConfig, library: Option<&Path>) -> Result<Conn> {
    if library.is_none() {
        if let Ok(c) = Conn::live(cfg.port) {
            return Ok(c);
        }
    } else if let Ok(mut c) = Conn::live(cfg.port) {
        // Use the app when it has this very library open (a headless
        // session couldn't open it anyway: the app holds its lock).
        if let Some(open) = c.exec("library.info", json!({})).ok().and_then(|i| library_path(&i)) {
            if same_path(&open, library.unwrap()) {
                return Ok(c);
            }
        }
    }
    let cli = find_cli(cfg).ok_or_else(|| {
        anyhow!("LightCraft isn't running with --control {}, and lightcraft-cli wasn't found. Start LightCraft with `--control {}` or set the path to lightcraft-cli in Setup.", cfg.port, cfg.port)
    })?;
    let lib = library.map(Path::to_path_buf).or(cfg.library.as_ref().map(PathBuf::from)).or_else(default_library);
    Conn::headless(&cli, lib.as_deref())
}

fn same_path(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

fn library_path(info: &Value) -> Option<PathBuf> {
    ["path", "library", "folder", "libraryPath", "dir"]
        .iter()
        .find_map(|k| info.get(*k).and_then(Value::as_str))
        .map(PathBuf::from)
}

// ---------------------------------------------------------------------------
// Photos

#[derive(Debug, Clone, Default)]
pub struct LcPhoto {
    pub id: u64,
    pub path: Option<PathBuf>,
    pub rating: u8,
    /// 1 pick, 0 none, -1 reject.
    pub flag: i8,
    pub label: Option<String>,
    pub captured: Option<String>,
    pub keywords: Vec<String>,
    pub edited: bool,
}

fn file_path(v: &Value) -> Option<PathBuf> {
    // `Photo.source` serializes as `{"File": {"path": …}}` (a generated demo
    // photo has none); be lenient about the exact shape.
    let src = v.get("source")?;
    let p = src
        .get("File")
        .or_else(|| src.get("file"))
        .and_then(|f| f.get("path"))
        .or_else(|| src.get("path"))
        .and_then(Value::as_str)?;
    Some(PathBuf::from(p))
}

fn flag_of(v: &Value) -> i8 {
    match v.get("flag").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase().as_str() {
        "pick" | "picked" => 1,
        "reject" | "rejected" => -1,
        _ => 0,
    }
}

fn label_of(v: &Value) -> Option<String> {
    let l = v.get("label").and_then(Value::as_str)?;
    if l.is_empty() || l.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut c = l.chars();
    Some(c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default())
}

/// Every photo in the library (not the trash), with its file path.
pub fn list(conn: &mut Conn) -> Result<Vec<LcPhoto>> {
    let mut summaries = Vec::new();
    let mut offset = 0u64;
    loop {
        let page = conn.exec("catalog.query", json!({"filter": {}, "offset": offset, "limit": 1000}))?;
        let photos = page.get("photos").and_then(Value::as_array).cloned().unwrap_or_default();
        let total = page.get("total").and_then(Value::as_u64).unwrap_or(0);
        offset += photos.len() as u64;
        summaries.extend(photos);
        if offset >= total || summaries.is_empty() || offset == 0 {
            break;
        }
    }
    let mut out = Vec::with_capacity(summaries.len());
    for s in summaries {
        if s.get("deleted").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = s.get("id").and_then(Value::as_u64) else { continue };
        let detail = conn.exec("photo.inspect", json!({"id": id})).unwrap_or(Value::Null);
        out.push(LcPhoto {
            id,
            path: file_path(&detail),
            rating: s.get("rating").and_then(Value::as_u64).unwrap_or(0).min(5) as u8,
            flag: flag_of(&s),
            label: label_of(&s),
            captured: s.get("captured").and_then(Value::as_str).map(String::from),
            keywords: s
                .get("keywords")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|k| k.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            edited: s.get("edited").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    Ok(out)
}

/// Photos of a LightCraft library as `CatalogPhoto`s, develop settings in
/// Lightroom's names, so training and the Photos screen work unchanged.
pub fn catalog_photos(cfg: &LightCraftConfig, library: Option<&Path>) -> Result<Vec<CatalogPhoto>> {
    let mut conn = connect(cfg, library)?;
    let photos = list(&mut conn)?;
    let root = library.map(Path::to_path_buf);
    let dirs: Vec<PathBuf> = photos.iter().filter_map(|p| p.path.as_ref()?.parent().map(Path::to_path_buf)).collect();
    let base = folder_base(&dirs, root.as_deref());
    let mut out = Vec::with_capacity(photos.len());
    for p in photos {
        let Some(path) = p.path.clone() else { continue };
        let settings = if p.edited {
            conn.exec("develop.get", json!({"id": p.id})).map(|d| to_lightroom(&d)).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let folder = path.parent().map(|d| short_folder(d, root.as_deref(), base.as_deref())).unwrap_or_default();
        out.push(CatalogPhoto {
            id: p.id as i64,
            exists: path.exists(),
            path,
            pick: p.flag as f64,
            rating: Some(p.rating as f64),
            capture_time: p.captured,
            label: p.label,
            folder,
            retoucan: p.keywords.iter().any(|k| k == KEYWORD || k.ends_with(&format!("|{KEYWORD}"))),
            settings,
        });
    }
    Ok(out)
}

/// Photos are usually added in place, outside the library folder. To show
/// "Ceremony/" rather than a full path, folders are named relative to the
/// common ancestor of the photos' folders (or, when they all share one
/// folder, relative to its parent so its own name stays).
fn folder_base(dirs: &[PathBuf], root: Option<&Path>) -> Option<PathBuf> {
    let outside: Vec<&PathBuf> = dirs.iter().filter(|d| root.is_none_or(|r| !d.starts_with(r))).collect();
    let mut common = (*outside.first()?).clone();
    for d in &outside {
        while !d.starts_with(&common) {
            if !common.pop() {
                return None;
            }
        }
    }
    // A folder that is the ancestor itself would come out nameless.
    if outside.iter().any(|d| **d == common) {
        common.pop();
    }
    Some(common)
}

/// A photo folder as the Photos screen shows it: relative, with a trailing slash.
fn short_folder(dir: &Path, root: Option<&Path>, base: Option<&Path>) -> String {
    let rel = root
        .and_then(|r| dir.strip_prefix(r).ok())
        .or_else(|| base.and_then(|b| dir.strip_prefix(b).ok()))
        .filter(|r| !r.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| dir.file_name().map(PathBuf::from))
        .unwrap_or_else(|| dir.to_path_buf());
    let f = rel.to_string_lossy().replace('\\', "/");
    if f.is_empty() { f } else { format!("{f}/") }
}

// ---------------------------------------------------------------------------
// Lightroom names ↔ LightCraft develop settings

/// Global sliders: (Lightroom key, LightCraft settings path).
pub const GLOBAL: &[(&str, &str)] = &[
    ("Exposure2012", "light.exposure"),
    ("Contrast2012", "light.contrast"),
    ("Highlights2012", "light.highlights"),
    ("Shadows2012", "light.shadows"),
    ("Whites2012", "light.whites"),
    ("Blacks2012", "light.blacks"),
    ("Texture", "effects.texture"),
    ("Clarity2012", "effects.clarity"),
    ("Dehaze", "effects.dehaze"),
    ("Vibrance", "color.vibrance"),
    ("Saturation", "color.saturation"),
];

/// Local (mask) sliders: (Lightroom key, LightCraft `adjust` field, scale
/// from Lightroom's stored fraction). The same table LightCraft's own
/// Lightroom import uses (crates/engine/src/crs_masks.rs).
pub const LOCAL: &[(&str, &str, f64)] = &[
    ("LocalExposure2012", "exposure", 4.0),
    ("LocalContrast2012", "contrast", 100.0),
    ("LocalHighlights2012", "highlights", 100.0),
    ("LocalShadows2012", "shadows", 100.0),
    ("LocalWhites2012", "whites", 100.0),
    ("LocalBlacks2012", "blacks", 100.0),
    ("LocalClarity2012", "clarity", 100.0),
    ("LocalTexture", "texture", 100.0),
    ("LocalDehaze", "dehaze", 100.0),
    ("LocalTemperature", "temp", 100.0),
    ("LocalTint", "tint", 100.0),
    ("LocalSaturation", "saturation", 100.0),
    ("LocalHue", "hue", 100.0),
    ("LocalSharpness", "sharpness", 100.0),
    ("LocalLuminanceNoise", "noise", 100.0),
];

fn get_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |v, k| v.get(k))
}

fn put_path(out: &mut Value, path: &str, v: Value) {
    let mut cur = out;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        if !cur.is_object() {
            *cur = Value::Object(Map::new());
        }
        let Value::Object(m) = cur else { return };
        if parts.peek().is_none() {
            m.insert(p.to_string(), v);
            return;
        }
        cur = m.entry(p.to_string()).or_insert_with(|| Value::Object(Map::new()));
    }
}

/// Retoucan's per-photo settings (Lightroom names) → a partial LightCraft
/// develop JSON for `develop.merge`.
pub fn to_lightcraft(settings: &Map<String, Value>) -> Value {
    let mut out = json!({});
    for (lr, lc) in GLOBAL {
        if let Some(v) = settings.get(*lr).and_then(Value::as_f64) {
            put_path(&mut out, lc, json!(v));
        }
    }
    if let Some(t) = settings.get("Temperature").and_then(Value::as_f64) {
        // Kelvin, as Lightroom (and the style) uses on raws; LightCraft
        // reads it on the photo's own scale when it has one.
        let mut wb = json!({"mode": "custom", "temp": t, "scale": "kelvin"});
        if let Some(n) = settings.get("Tint").and_then(Value::as_f64) {
            wb["tint"] = json!(n);
        }
        out["wb"] = wb;
    }
    out
}

/// LightCraft develop JSON → the Lightroom-named settings the style model
/// learns from (`catalog::CatalogPhoto::settings`).
pub fn to_lightroom(dev: &Value) -> Value {
    let mut out = Map::new();
    // A neutral LightCraft photo counts as edited in the current process.
    out.insert("ProcessVersion".into(), json!("15.4"));
    for (lr, lc) in GLOBAL {
        if let Some(v) = get_path(dev, lc).and_then(Value::as_f64) {
            out.insert((*lr).into(), json!(v));
        }
    }
    if let Some(wb) = dev.get("wb") {
        let mode = wb.get("mode").and_then(Value::as_str).unwrap_or("asShot");
        let kelvin = wb.get("scale").and_then(Value::as_str) == Some("kelvin");
        if mode == "custom" && kelvin {
            out.insert("WhiteBalance".into(), json!("Custom"));
            if let Some(t) = wb.get("temp").and_then(Value::as_f64) {
                out.insert("Temperature".into(), json!(t));
            }
            if let Some(t) = wb.get("tint").and_then(Value::as_f64) {
                out.insert("Tint".into(), json!(t));
            }
        } else {
            // relative or named white balance can't teach a Kelvin value
            out.insert("WhiteBalance".into(), json!(if mode == "auto" { "Auto" } else { "As Shot" }));
        }
    }
    // Masks, as Lightroom's mask groups, so learn_retouch reads them.
    if let Some(masks) = dev.get("masks").and_then(Value::as_array) {
        let groups: Vec<Value> = masks
            .iter()
            .map(|m| {
                let mut g = Map::new();
                g.insert("CorrectionName".into(), json!(mask_label(m)));
                if let Some(adj) = m.get("adjust") {
                    for (lr, lc, scale) in LOCAL {
                        if let Some(v) = adj.get(*lc).and_then(Value::as_f64).filter(|v| *v != 0.0) {
                            g.insert((*lr).into(), json!(v / scale));
                        }
                    }
                }
                Value::Object(g)
            })
            .collect();
        if !groups.is_empty() {
            out.insert("MaskGroupBasedCorrections".into(), Value::Array(groups));
        }
    }
    Value::Object(out)
}

/// A mask's name, plus the kind of its first selection, so a plain
/// "Mask 3" of kind sky still teaches the sky retouch. Shapes serialize as
/// `{"kind": "sky"}`, `{"kind": "prompt", "text": "teeth", "seg": …}`.
fn mask_label(m: &Value) -> String {
    let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    let shape = first_shape(m);
    let kind = shape.and_then(|s| s.get("kind")).and_then(Value::as_str).unwrap_or("");
    let text = shape.and_then(|s| s.get("text")).and_then(Value::as_str).unwrap_or("");
    let kind = match kind {
        "subject" => "Subject".to_string(),
        "sky" => "Sky".to_string(),
        "background" => "Background".to_string(),
        "prompt" => prompt_label(text).unwrap_or(text).to_string(),
        _ => String::new(),
    };
    if name.contains(&kind) { name } else { format!("{name} {kind}").trim().to_string() }
}

fn first_shape(m: &Value) -> Option<&Value> {
    m.get("components").and_then(Value::as_array).and_then(|c| c.first()).and_then(|c| c.get("shape"))
}

/// Descriptions that match Retoucan's face retouches, in the words
/// `presets::RETOUCH.learn_from` looks for.
fn prompt_label(text: &str) -> Option<&'static str> {
    let t = text.to_lowercase();
    if t.contains("teeth") {
        Some("Teeth")
    } else if t.contains("eye") || t.contains("iris") {
        Some("Eyes")
    } else if t.contains("skin") || t.contains("face") {
        Some("Skin")
    } else {
        None
    }
}

/// How Retoucan's retouches become LightCraft masks: (mask kind, prompt).
/// Subject, sky and background are LightCraft's automatic selections;
/// face parts are described to its SAM 3 model.
fn retouch_mask(id: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match id {
        "subject" => ("subject", None),
        "background" => ("background", None),
        "sky" => ("sky", None),
        "skin" => ("prompt", Some("face skin")),
        "teeth" => ("prompt", Some("teeth")),
        "eyes" => ("prompt", Some("eyes")),
        _ => return None,
    })
}

/// Retouches LightCraft finds with its SAM 3 model (described masks).
pub fn needs_sam3(id: &str) -> bool {
    matches!(retouch_mask(id), Some(("prompt", _)))
}

/// Is LightCraft's SAM 3 model installed, so described masks work?
pub fn face_masks_ready(conn: &mut Conn) -> bool {
    conn.exec("segment.model.status", json!({}))
        .map(|s| s.get("available").and_then(Value::as_bool) != Some(false) && s.get("installed").and_then(Value::as_bool) == Some(true))
        .unwrap_or(false)
}

/// A retouch's local values (Lightroom fractions) → LightCraft `adjust`.
pub fn local_values(locals: &BTreeMap<String, f64>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in locals {
        if let Some((_, lc, scale)) = LOCAL.iter().find(|(lr, _, _)| lr == k) {
            out.insert((*lc).into(), json!(((v * scale) * 1e4).round() / 1e4));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// State

#[derive(Debug, Clone, Default, Serialize)]
pub struct LcState {
    pub running: bool,
    pub library: Option<String>,
    pub selected: Vec<String>,
    pub cli: Option<String>,
    /// Whether the running app has the SAM 3 model for skin, teeth and eyes.
    pub face_masks: Option<bool>,
}

/// Is the app up, which library is open, what's selected (as file paths).
pub fn state(cfg: &LightCraftConfig) -> LcState {
    let cli = find_cli(cfg).map(|p| p.to_string_lossy().into_owned());
    let Ok(mut c) = Conn::live(cfg.port) else {
        return LcState { cli, library: cfg.library.clone().or_else(|| default_library().map(|p| p.to_string_lossy().into_owned())), ..Default::default() };
    };
    let library = c.exec("library.info", json!({})).ok().and_then(|i| library_path(&i)).map(|p| p.to_string_lossy().into_owned());
    let ids: Vec<u64> = c
        .exec("library.state", json!({}))
        .ok()
        .and_then(|s| s.get("selection").and_then(|s| s.get("ids")).cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let mut selected = Vec::new();
    for id in ids.into_iter().take(5000) {
        if let Some(p) = c.exec("photo.inspect", json!({"id": id})).ok().as_ref().and_then(file_path) {
            selected.push(p.to_string_lossy().into_owned());
        }
    }
    let face_masks = Some(face_masks_ready(&mut c));
    LcState { running: true, library, selected, cli, face_masks }
}

// ---------------------------------------------------------------------------
// Editing

/// One edit job, the LightCraft twin of the Lua job file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub look: Option<JobLook>,
    pub retouch: Vec<JobRetouch>,
    pub photos: Vec<JobPhoto>,
    pub collection: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobLook {
    pub name: String,
    pub group: String,
    pub path: PathBuf,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRetouch {
    pub id: String,
    pub label: String,
    /// LightCraft `adjust` values.
    pub adjust: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobPhoto {
    pub path: PathBuf,
    /// Final settings in Lightroom names (style + look blended).
    pub settings: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct JobResult {
    pub applied: usize,
    pub skipped: usize,
    pub message: String,
}

pub fn build_retouch(ids: &[String], learned: &BTreeMap<String, BTreeMap<String, f64>>) -> Vec<JobRetouch> {
    ids.iter()
        .filter_map(|id| {
            let r = presets::RETOUCH.iter().find(|r| r.id == id)?;
            let locals = learned
                .get(r.id)
                .cloned()
                .unwrap_or_else(|| r.defaults.iter().map(|(k, v)| (k.to_string(), *v)).collect());
            Some(JobRetouch { id: r.id.into(), label: r.label.into(), adjust: local_values(&locals) })
        })
        .collect()
}

/// Paths → photo ids in the open library. Compares canonical paths, and
/// matches only by file name when that is unambiguous.
fn resolve_ids(conn: &mut Conn, paths: &[PathBuf]) -> Result<HashMap<PathBuf, u64>> {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let wanted: HashMap<PathBuf, PathBuf> = paths.iter().map(|p| (canon(p), p.clone())).collect();
    let names: std::collections::HashSet<String> =
        paths.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase())).collect();
    let mut out = HashMap::new();
    let mut offset = 0u64;
    loop {
        let page = conn.exec("catalog.query", json!({"filter": {}, "offset": offset, "limit": 1000}))?;
        let photos = page.get("photos").and_then(Value::as_array).cloned().unwrap_or_default();
        let total = page.get("total").and_then(Value::as_u64).unwrap_or(0);
        if photos.is_empty() {
            break;
        }
        offset += photos.len() as u64;
        for s in photos {
            let name = s.get("fileName").and_then(Value::as_str).unwrap_or("").to_lowercase();
            if !names.contains(&name) || s.get("copyOf").is_some_and(|c| !c.is_null()) {
                continue;
            }
            let Some(id) = s.get("id").and_then(Value::as_u64) else { continue };
            let Some(path) = conn.exec("photo.inspect", json!({"id": id})).ok().as_ref().and_then(file_path) else { continue };
            if let Some(orig) = wanted.get(&canon(&path)) {
                out.entry(orig.clone()).or_insert(id);
            }
        }
        if offset >= total {
            break;
        }
    }
    Ok(out)
}

/// The look's LightCraft preset id, importing the Lightroom preset file the
/// first time (LightCraft maps its crs: fields itself).
fn look_preset(conn: &mut Conn, look: &JobLook) -> Result<String> {
    let norm = |s: &str| s.trim().to_lowercase();
    let find = |list: &Value| {
        list.as_array().and_then(|a| {
            a.iter()
                .find(|p| {
                    p.get("name").and_then(Value::as_str).map(norm) == Some(norm(&look.name))
                        && p.get("group").and_then(Value::as_str).map(norm) == Some(norm(&look.group))
                })
                .and_then(|p| p.get("id").and_then(Value::as_str).map(String::from))
        })
    };
    if let Some(id) = find(&conn.exec("presets.list", json!({}))?) {
        return Ok(id);
    }
    let r = conn.exec("preset.import", json!({"paths": [look.path], "group": look.group}))?;
    if let Some(id) = r
        .get("imported")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|p| p.get("id").and_then(Value::as_str))
    {
        return Ok(id.into());
    }
    // already there under the name LightCraft gave it
    find(&conn.exec("presets.list", json!({}))?).ok_or_else(|| anyhow!("LightCraft couldn't import the look {}", look.name))
}

/// Where the pre-Retoucan develop settings of each photo are kept, so undo
/// works like Lightroom's "Before Retoucan" snapshot.
fn before_dir(library: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    library.hash(&mut h);
    crate::engine::app_dir().join("lightcraft-before").join(format!("{:016x}", h.finish()))
}

fn library_key(conn: &mut Conn) -> String {
    conn.exec("library.info", json!({}))
        .ok()
        .and_then(|i| library_path(&i))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "default".into())
}

fn is_retoucan_mask(m: &Value) -> bool {
    m.get("name").and_then(Value::as_str).is_some_and(|n| n.starts_with("Retoucan "))
}

/// Progress callback: (stage, done, total).
pub type Report<'a> = &'a dyn Fn(&str, usize, usize);

/// Apply an edit job in LightCraft.
pub fn apply(cfg: &LightCraftConfig, job: &Job, report: Report) -> Result<JobResult> {
    let mut conn = connect(cfg, None)?;
    let lib = library_key(&mut conn);
    let before = before_dir(&lib);
    std::fs::create_dir_all(&before)?;
    let paths: Vec<PathBuf> = job.photos.iter().map(|p| p.path.clone()).collect();
    let ids = resolve_ids(&mut conn, &paths)?;
    let mut notes = Vec::new();

    let preset = match &job.look {
        Some(l) => match look_preset(&mut conn, l) {
            Ok(id) => Some(id),
            Err(e) => {
                notes.push(format!("Look \"{}\" couldn't be used in LightCraft: {e}", l.name));
                None
            }
        },
        None => None,
    };

    // Skin, teeth and eyes need LightCraft's optional SAM 3 model. Without
    // it, skip them up front with one note instead of failing on every photo.
    let mut retouch = job.retouch.clone();
    if retouch.iter().any(|r| needs_sam3(&r.id)) && !face_masks_ready(&mut conn) {
        let skipped: Vec<String> = retouch.iter().filter(|r| needs_sam3(&r.id)).map(|r| r.label.clone()).collect();
        retouch.retain(|r| !needs_sam3(&r.id));
        notes.push(format!("Skipped {}: they need LightCraft's optional SAM 3 model (Masking ▸ Object offers the download).", skipped.join(", ")));
    }

    let total = job.photos.len();
    let (mut applied, mut skipped) = (0, 0);
    let mut edited = Vec::new();
    let mut mask_failures: BTreeMap<String, String> = BTreeMap::new();
    let mut attention = Vec::new();
    for (i, item) in job.photos.iter().enumerate() {
        report("Applying edits", i, total);
        let Some(&id) = ids.get(&item.path) else {
            skipped += 1;
            continue;
        };
        let r = (|| -> Result<bool> {
            conn.exec("library.select", json!({"ids": [id], "active": id}))?;
            // Keep the photo's pre-Retoucan settings once: re-editing must not
            // overwrite the true original.
            let snap = before.join(format!("{id}.json"));
            if !snap.exists() {
                let d = conn.exec("develop.get", json!({"id": id}))?;
                std::fs::write(&snap, serde_json::to_vec(&d)?)?;
            } else {
                // re-edit: drop the masks Retoucan added last time
                let d = conn.exec("develop.get", json!({"id": id}))?;
                if let Some(masks) = d.get("masks").and_then(Value::as_array) {
                    if masks.iter().any(is_retoucan_mask) {
                        let keep: Vec<Value> = masks.iter().filter(|m| !is_retoucan_mask(m)).cloned().collect();
                        conn.exec("develop.merge", json!({"settings": {"masks": keep}, "label": "Retoucan"}))?;
                    }
                }
            }
            if let (Some(pid), Some(l)) = (&preset, &job.look) {
                conn.exec("preset.apply", json!({"id": pid, "amount": (l.amount * 100.0).round(), "ids": [id]}))?;
                conn.exec("library.select", json!({"ids": [id], "active": id}))?;
            }
            // The style's sliders (already blended with the look at its
            // amount) on top of the look, as in Lightroom.
            conn.exec("develop.merge", json!({"settings": to_lightcraft(&item.settings), "label": "Retoucan"}))?;
            let mut pending = false;
            for r in &retouch {
                let Some((kind, prompt)) = retouch_mask(&r.id) else { continue };
                let mut p = json!({"kind": kind, "name": format!("Retoucan {}", r.label)});
                if let Some(t) = prompt {
                    p["text"] = json!(t);
                }
                match conn.exec("mask.add", p) {
                    Ok(v) if v.get("pending").and_then(Value::as_bool) == Some(true) => {
                        // A described mask is found in the background; its
                        // effect is set once it exists (see finish_masks).
                        pending = true;
                    }
                    Ok(_) => {
                        conn.exec("mask.adjust", json!({"values": r.adjust}))?;
                    }
                    Err(e) => {
                        mask_failures.entry(r.label.clone()).or_insert_with(|| e.to_string());
                    }
                }
            }
            conn.exec("photo.setMeta", json!({"ids": [id], "addKeywords": [KEYWORD]}))?;
            Ok(pending)
        })();
        match r {
            Ok(pending) => {
                applied += 1;
                edited.push((id, pending));
            }
            Err(e) => {
                skipped += 1;
                notes.push(format!("{}: {e}", item.path.display()));
            }
        }
    }
    report("Applying edits", total, total);

    // Described masks (skin, teeth, eyes) arrive a moment later in the app:
    // give them their effect, and drop the ones that found nothing.
    if edited.iter().any(|(_, p)| *p) {
        let waiting: Vec<u64> = edited.iter().filter(|(_, p)| *p).map(|(id, _)| *id).collect();
        let (removed, unfinished) = finish_masks(&mut conn, &waiting, &retouch, report);
        attention.extend(unfinished);
        if removed > 0 {
            notes.push(format!("Removed {removed} masks that had nothing to find (like skin with no people)."));
        }
    }
    if !mask_failures.is_empty() {
        let list: Vec<String> = mask_failures.iter().map(|(k, e)| format!("{k} ({e})")).collect();
        notes.push(format!("Some retouches were skipped: {}. Face retouches need LightCraft's optional SAM 3 model (Masking ▸ Object).", list.join("; ")));
    }
    let edited_ids: Vec<u64> = edited.iter().map(|(id, _)| *id).collect();
    if let Some(c) = &job.collection {
        if let Err(e) = show_in_album(&mut conn, c, &edited_ids) {
            notes.push(format!("Couldn't make the \"{c}\" album: {e}"));
        }
    }
    if !attention.is_empty() {
        let _ = show_in_album(&mut conn, ATTENTION, &attention);
        notes.push(format!("{} photos have masks LightCraft hasn't finished; they are in the \"{ATTENTION}\" album.", attention.len()));
    }
    if !conn.is_live() {
        let _ = conn.exec("library.compact", json!({}));
    }
    if skipped > 0 && ids.len() < paths.len() {
        notes.push(format!("{} photos are not in this LightCraft library.", paths.len() - ids.len()));
    }
    Ok(JobResult { applied, skipped, message: notes.join(" ") })
}

/// Wait for described masks, set their effect, and remove the empty ones.
/// Returns (masks removed, photos still waiting).
fn finish_masks(conn: &mut Conn, ids: &[u64], retouch: &[JobRetouch], report: Report) -> (usize, Vec<u64>) {
    let mut removed = 0;
    let mut waiting = Vec::new();
    for (i, &id) in ids.iter().enumerate() {
        // LightCraft creates a described mask only when it finds something
        // (~0.6 s a description on a GPU, a few seconds on a CPU), so one
        // still missing after this long had nothing to find.
        let deadline = std::time::Instant::now() + Duration::from_secs(if i == 0 { 30 } else { 10 });
        report("Detecting masks", i, ids.len());
        let wanted: Vec<&JobRetouch> = retouch.iter().filter(|r| matches!(retouch_mask(&r.id), Some((_, Some(_))))).collect();
        let mut done = false;
        while !done {
            let Ok(d) = conn.exec("develop.get", json!({"id": id})) else { break };
            let masks = d.get("masks").and_then(Value::as_array).cloned().unwrap_or_default();
            let found: Vec<&JobRetouch> =
                wanted.iter().copied().filter(|r| masks.iter().any(|m| m.get("name").and_then(Value::as_str) == Some(&format!("Retoucan {}", r.label)))).collect();
            done = found.len() == wanted.len() || std::time::Instant::now() > deadline;
            if !done {
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
            let _ = conn.exec("library.select", json!({"ids": [id], "active": id}));
            let mut changed = false;
            let mut keep = Vec::new();
            for mut m in masks {
                let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                if let Some(r) = wanted.iter().find(|r| name == format!("Retoucan {}", r.label)) {
                    if mask_is_empty(&m) {
                        removed += 1;
                        changed = true;
                        continue;
                    }
                    let adj = m.get("adjust").cloned().unwrap_or(json!({}));
                    let mut adj = adj.as_object().cloned().unwrap_or_default();
                    for (k, v) in &r.adjust {
                        adj.insert(k.clone(), v.clone());
                    }
                    m["adjust"] = Value::Object(adj);
                    changed = true;
                }
                keep.push(m);
            }
            if changed {
                let _ = conn.exec("develop.merge", json!({"settings": {"masks": keep}, "label": "Retoucan masks"}));
            }
            // A retouch LightCraft is still working on after the wait (it
            // shows "Selecting…" under the mask tiles) needs a second look.
            if found.len() < wanted.len() && still_selecting(conn) {
                waiting.push(id);
            }
        }
    }
    report("Detecting masks", ids.len(), ids.len());
    (removed, waiting)
}

/// Is the app still running a selection (`activity.list` has a segment task)?
fn still_selecting(conn: &mut Conn) -> bool {
    conn.exec("activity.list", json!({}))
        .ok()
        .and_then(|a| a.get("tasks").and_then(Value::as_array).cloned())
        .is_some_and(|t| {
            t.iter().any(|x| {
                let s = format!("{} {}", x.get("kind").and_then(Value::as_str).unwrap_or(""), x.get("label").and_then(Value::as_str).unwrap_or(""));
                let s = s.to_lowercase();
                s.contains("segment") || s.contains("select") || s.contains("mask")
            })
        })
}

/// A described mask whose segmentation came back without a selection.
fn mask_is_empty(m: &Value) -> bool {
    let Some(comps) = m.get("components").and_then(Value::as_array) else { return false };
    !comps.is_empty()
        && comps.iter().all(|c| {
            let Some(shape) = c.get("shape") else { return false };
            shape.get("kind").and_then(Value::as_str) == Some("prompt")
                && match shape.get("seg") {
                    None | Some(Value::Null) => true,
                    Some(seg) => seg.get("empty").and_then(Value::as_bool) == Some(true),
                }
        })
}

/// Put photos in an album (emptied first) and show it.
fn show_in_album(conn: &mut Conn, name: &str, ids: &[u64]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let albums = conn.exec("albums.list", json!({})).unwrap_or(Value::Null);
    let existing = find_album(&albums, name);
    conn.exec("library.select", json!({"ids": ids, "active": ids[0]}))?;
    let id = match existing {
        Some(a) => {
            let inside: Vec<u64> = conn
                .exec("catalog.query", json!({"filter": {"album": a}, "limit": 100000}))
                .ok()
                .and_then(|r| r.get("photos").cloned())
                .and_then(|p| p.as_array().map(|a| a.iter().filter_map(|x| x.get("id").and_then(Value::as_u64)).collect()))
                .unwrap_or_default();
            if !inside.is_empty() {
                conn.exec("album.removePhotos", json!({"id": a, "ids": inside}))?;
                conn.exec("library.select", json!({"ids": ids, "active": ids[0]}))?;
            }
            conn.exec("album.addPhotos", json!({"id": a, "ids": ids}))?;
            a
        }
        None => conn
            .exec("album.create", json!({"name": name, "addSelected": true}))?
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("album.create gave no id"))?,
    };
    if conn.is_live() {
        let _ = conn.exec("library.source", json!({"kind": "album", "id": id}));
    }
    Ok(())
}

fn find_album(v: &Value, name: &str) -> Option<u64> {
    match v {
        Value::Array(a) => a.iter().find_map(|x| find_album(x, name)),
        Value::Object(o) => {
            if o.get("name").and_then(Value::as_str) == Some(name) && o.get("folder").and_then(Value::as_bool) != Some(true) {
                return o.get("id").and_then(Value::as_u64);
            }
            ["albums", "children"].iter().find_map(|k| o.get(*k).and_then(|c| find_album(c, name)))
        }
        _ => None,
    }
}

/// "undo" (back to the settings before Retoucan, keeping masks added since
/// by hand), "cleanup" (keep the edits, forget the saved settings) or
/// "check" (finish described masks, drop empty ones).
pub fn action(cfg: &LightCraftConfig, action: &str, paths: &[PathBuf], report: Report) -> Result<JobResult> {
    let mut conn = connect(cfg, None)?;
    let before = before_dir(&library_key(&mut conn));
    let ids = resolve_ids(&mut conn, paths)?;
    let (mut done, mut skipped) = (0, 0);
    let mut notes = Vec::new();
    if action == "check" {
        let all: Vec<u64> = paths.iter().filter_map(|p| ids.get(p).copied()).collect();
        let cfgd = crate::engine::load_config();
        let learned = cfgd.style.as_deref().and_then(|s| crate::engine::load_style(s).ok()).map(|m| m.retouch).unwrap_or_default();
        let retouch = build_retouch(&cfgd.retouch, &learned);
        let (removed, waiting) = finish_masks(&mut conn, &all, &retouch, report);
        if removed > 0 {
            notes.push(format!("Removed {removed} masks that had nothing to find."));
        }
        if !waiting.is_empty() {
            let _ = show_in_album(&mut conn, ATTENTION, &waiting);
            notes.push(format!("{} photos still have unfinished masks; they are in the \"{ATTENTION}\" album.", waiting.len()));
        }
        return Ok(JobResult { applied: all.len(), skipped: paths.len() - all.len(), message: notes.join(" ") });
    }
    for (i, p) in paths.iter().enumerate() {
        report(if action == "undo" { "Undoing" } else { "Cleaning up" }, i, paths.len());
        let Some(&id) = ids.get(p) else {
            skipped += 1;
            continue;
        };
        let snap = before.join(format!("{id}.json"));
        let Ok(bytes) = std::fs::read(&snap) else {
            skipped += 1;
            continue;
        };
        if action == "undo" {
            let r = (|| -> Result<()> {
                let mut old: Value = serde_json::from_slice(&bytes)?;
                let now = conn.exec("develop.get", json!({"id": id}))?;
                // masks the photographer added after Retoucan stay
                let old_ids: Vec<Value> =
                    old.get("masks").and_then(Value::as_array).map(|a| a.iter().filter_map(|m| m.get("id").cloned()).collect()).unwrap_or_default();
                let added: Vec<Value> = now
                    .get("masks")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter(|m| !is_retoucan_mask(m) && !m.get("id").is_some_and(|i| old_ids.contains(i))).cloned().collect())
                    .unwrap_or_default();
                if let Some(o) = old.as_object_mut() {
                    o.remove("process");
                    let mut masks = o.get("masks").and_then(Value::as_array).cloned().unwrap_or_default();
                    masks.extend(added);
                    o.insert("masks".into(), Value::Array(masks));
                }
                conn.exec("library.select", json!({"ids": [id], "active": id}))?;
                conn.exec("develop.reset", json!({"ids": [id]}))?;
                conn.exec("develop.merge", json!({"settings": old, "label": "Undo Retoucan"}))?;
                conn.exec("photo.setMeta", json!({"ids": [id], "removeKeywords": [KEYWORD]}))?;
                Ok(())
            })();
            if let Err(e) = r {
                notes.push(format!("{}: {e}", p.display()));
                skipped += 1;
                continue;
            }
        }
        let _ = std::fs::remove_file(&snap);
        done += 1;
    }
    report("Done", paths.len(), paths.len());
    if !conn.is_live() {
        let _ = conn.exec("library.compact", json!({}));
    }
    if skipped > 0 {
        notes.push(format!("{skipped} photos had no Retoucan edit to {action}."));
    }
    Ok(JobResult { applied: done, skipped, message: notes.join(" ") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliders_round_trip() {
        let mut lr = Map::new();
        lr.insert("Exposure2012".into(), json!(0.35));
        lr.insert("Contrast2012".into(), json!(-12.0));
        lr.insert("Temperature".into(), json!(5200.0));
        lr.insert("Tint".into(), json!(8.0));
        lr.insert("WhiteBalance".into(), json!("Custom"));
        let lc = to_lightcraft(&lr);
        assert_eq!(lc["light"]["exposure"], json!(0.35));
        assert_eq!(lc["light"]["contrast"], json!(-12.0));
        assert_eq!(lc["wb"]["temp"], json!(5200.0));
        assert_eq!(lc["wb"]["scale"], json!("kelvin"));
        let back = to_lightroom(&lc);
        assert_eq!(back["Exposure2012"], json!(0.35));
        assert_eq!(back["Temperature"], json!(5200.0));
        assert_eq!(back["WhiteBalance"], json!("Custom"));
        assert!(back.get("ProcessVersion").is_some());
    }

    #[test]
    fn relative_white_balance_teaches_nothing() {
        let back = to_lightroom(&json!({"wb": {"mode": "custom", "temp": 6800.0, "tint": 3.0}}));
        assert_eq!(back["WhiteBalance"], json!("As Shot"));
        assert!(back.get("Temperature").is_none());
    }

    #[test]
    fn local_values_use_lightcrafts_scale() {
        let mut l = BTreeMap::new();
        l.insert("LocalExposure2012".to_string(), 0.08);
        l.insert("LocalTexture".to_string(), -0.2);
        let v = local_values(&l);
        assert_eq!(v["exposure"], json!(0.32));
        assert_eq!(v["texture"], json!(-20.0));
    }

    #[test]
    fn masks_teach_retouch() {
        let dev = json!({"masks": [{"name": "Mask 2", "components": [{"op": "add", "shape": {"kind": "sky"}}], "adjust": {"exposure": -0.4, "saturation": 5.0}}]});
        let lr = to_lightroom(&dev);
        let g = &lr["MaskGroupBasedCorrections"][0];
        assert!(g["CorrectionName"].as_str().unwrap().contains("Sky"));
        assert_eq!(g["LocalExposure2012"], json!(-0.1));
        assert_eq!(g["LocalSaturation"], json!(0.05));
    }

    #[test]
    fn described_masks_are_labelled_and_checked() {
        let m = json!({"name": "Mask 4", "components": [{"shape": {"kind": "prompt", "text": "teeth"}}]});
        assert_eq!(mask_label(&m), "Mask 4 Teeth");
        assert!(mask_is_empty(&m), "no segmentation yet counts as nothing found");
        let found = json!({"name": "x", "components": [{"shape": {"kind": "prompt", "text": "teeth", "seg": {"w": 4}}}]});
        assert!(!mask_is_empty(&found));
        let named = json!({"name": "Retoucan Deepen sky", "components": [{"shape": {"kind": "sky"}}]});
        assert_eq!(mask_label(&named), "Retoucan Deepen sky Sky");
    }

    #[test]
    fn photo_paths_from_inspect() {
        let v = json!({"source": {"path": "/x/IMG_1.CR3", "type": "file"}});
        assert_eq!(file_path(&v), Some(PathBuf::from("/x/IMG_1.CR3")));
    }

    #[test]
    fn albums_are_found_in_the_tree() {
        let v = json!([{"id": 1, "name": "Trips", "folder": true, "children": [{"id": 7, "name": "Retoucan test batch", "folder": false}]}]);
        assert_eq!(find_album(&v, "Retoucan test batch"), Some(7));
        assert_eq!(find_album(&v, "Trips"), None);
    }

    #[test]
    fn folders_are_short() {
        use std::path::{Path, PathBuf};
        let shoot = PathBuf::from("/photos/2026/wedding");
        let dirs = vec![shoot.join("Ceremony"), shoot.join("Reception"), shoot.join("Reception")];
        let base = super::folder_base(&dirs, Some(Path::new("/lib"))).unwrap();
        assert_eq!(super::short_folder(&dirs[0], Some(Path::new("/lib")), Some(&base)), "Ceremony/");
        assert_eq!(super::short_folder(&dirs[1], None, Some(&base)), "Reception/");
        // one folder keeps its own name
        let one = vec![shoot.clone(), shoot.clone()];
        let base = super::folder_base(&one, None).unwrap();
        assert_eq!(super::short_folder(&shoot, None, Some(&base)), "wedding/");
        // a folder that contains another one stays named too
        let nested = vec![shoot.clone(), shoot.join("Extra")];
        let base = super::folder_base(&nested, None).unwrap();
        assert_eq!(super::short_folder(&shoot, None, Some(&base)), "wedding/");
        assert_eq!(super::short_folder(&shoot.join("Extra"), None, Some(&base)), "wedding/Extra/");
        // photos copied into the library stay relative to it
        let lib = Path::new("/lib");
        assert_eq!(super::short_folder(&lib.join("Originals/2026"), Some(lib), None), "Originals/2026/");
    }

    #[test]
    fn face_retouches_need_sam3() {
        assert!(super::needs_sam3("skin") && super::needs_sam3("teeth") && super::needs_sam3("eyes"));
        assert!(!super::needs_sam3("subject") && !super::needs_sam3("sky") && !super::needs_sam3("background"));
    }

}
