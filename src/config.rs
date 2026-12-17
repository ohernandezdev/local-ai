//! Config: $LOCAL_AI_CONFIG or ~/.config/local-ai/config.toml merged over the defaults.

use crate::paths;
use crate::text::{self, Obj};
use crate::{crash, die};
use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const GIB: f64 = 1073741824.0;
pub const OOM_SCORE_ADJ: i32 = 800;
pub const RUN_PREFIX: &str = "local-ai-run-";
pub const GUARD_EXIT: i32 = 3;
/// Process names (comm or argv[0]) that hold an LLM. strata-host is the name Strata's engine runs under; basalt is
/// Basalt's engine (`basalt --serve`, started by `basalt serve`) and basalt-vision its image encoder.
pub const LLM_PROCESS_NAMES: [&str; 7] = [
    "llama-server",
    "strata",
    "strata-host",
    "strata-vision",
    "strata-q4-lite",
    "basalt",
    "basalt-vision",
];

#[derive(Clone, Debug)]
pub struct Service {
    pub name: String,
    /// Empty for Firecrawl (Docker Compose) and for a falsy configured unit.
    pub unit: String,
    /// Type name of a configured unit that is not a string (`5`, `false`): commands that pass it to systemctl
    /// fail with a TypeError, as they always have.
    pub unit_type_error: Option<&'static str>,
    pub port: String,
    pub health: String,
    pub desc: &'static str,
}

impl Service {
    pub fn has_unit(&self) -> bool {
        !self.unit.is_empty()
    }

    /// The unit as a command argument.
    pub fn unit_arg(&self) -> &str {
        if let Some(t) = self.unit_type_error {
            crash(
                "TypeError",
                &format!("expected str, bytes or os.PathLike object, not {t}"),
            );
        }
        &self.unit
    }
}

pub struct Config {
    pub services: Vec<Service>,
    pub models_ini: Option<PathBuf>,
    pub comfy_models: PathBuf,
    pub comfy_dir: PathBuf,
    pub firecrawl_dir: Option<PathBuf>,
    pub default_model: Value,
    pub pipelines: Value,
    pub memory_max: String,
    pub memory_swap_max: String,
    pub min_available_gb: f64,
    /// [comfy] command with `~` expanded (as install.sh renders it into the unit): the base of a launch drop-in.
    pub comfy_command: String,
    /// [comfy.profiles.NAME] tables, checked when one is used (`up comfy --profile NAME`).
    pub comfy_profiles: Obj,
    /// [run] watchdog: stop a `local-ai run` command when MemAvailable falls below this (GiB; 0 = off) ...
    pub watchdog_min_available_gb: f64,
    /// ... or when the system's swap grows by more than this since the command started (GiB; 0 = off).
    pub watchdog_swap_growth_gb: f64,
    /// [gpu] lock: a flock(1) file that GPU jobs serialize on; `run --gpu` takes it, `status` shows its holder.
    pub gpu_lock: Option<PathBuf>,
}

impl Config {
    pub fn svc(&self, name: &str) -> &Service {
        self.services
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| crash("KeyError", &text::quoted(name)))
    }

    pub fn has(&self, name: &str) -> bool {
        self.services.iter().any(|s| s.name == name)
    }

    pub fn names(&self) -> Vec<String> {
        self.services.iter().map(|s| s.name.clone()).collect()
    }

    pub fn llm_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.svc("llm").port)
    }

    pub fn comfy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.svc("comfy").port)
    }

    /// GROUPS: gpu = llm + comfy, all = every configured service.
    pub fn group(&self, name: &str) -> Option<Vec<String>> {
        match name {
            "gpu" => Some(vec!["llm".into(), "comfy".into()]),
            "all" => Some(self.names()),
            _ => None,
        }
    }
}

/// A falsy unit (empty string, false, 0) behaves like "no unit" everywhere a unit is checked.
fn unit_type_error(v: &Value) -> Option<&'static str> {
    match v {
        Value::String(_) => None,
        Value::Null => Some("NoneType"),
        Value::Bool(_) => Some("bool"),
        Value::Number(n) if n.is_f64() => Some("float"),
        Value::Number(_) => Some("int"),
        Value::Array(_) => Some("list"),
        Value::Object(_) => Some("dict"),
    }
}

fn unit_of(v: &Value) -> String {
    if text::truthy(v) {
        text::show(v)
    } else {
        String::new()
    }
}

/// The home directory as a path (`~` expanded, trailing slash dropped).
pub fn home() -> String {
    paths::normalize(&paths::expanduser("~"))
}

pub fn config_path() -> PathBuf {
    match std::env::var_os("LOCAL_AI_CONFIG") {
        Some(p) => PathBuf::from(paths::normalize(&p.to_string_lossy())),
        None => PathBuf::from(format!("{}/.config/local-ai/config.toml", home())),
    }
}

/// TOML -> JSON value (tables keep their order).
pub fn toml_to_value(v: &toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => json!(i),
        toml::Value::Float(f) => text::float_value(*f),
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(a) => Value::Array(a.iter().map(toml_to_value).collect()),
        toml::Value::Table(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.clone(), toml_to_value(v)))
                .collect(),
        ),
    }
}

/// Parse a TOML file into ordered values, or exit 1 with the error class and message.
pub fn read_toml(path: &Path) -> Obj {
    let text = match std::fs::read(path) {
        Ok(b) => match String::from_utf8(b) {
            Ok(s) => s,
            Err(e) => crash("UnicodeDecodeError", &e.to_string()),
        },
        Err(e) => crash(
            crate::system::os_error_name(&e),
            &crate::system::os_error_text(&e, path),
        ),
    };
    match text.parse::<toml::Table>() {
        Ok(t) => t
            .iter()
            .map(|(k, v)| (k.clone(), toml_to_value(v)))
            .collect(),
        Err(e) => crash("tomllib.TOMLDecodeError", e.message()),
    }
}

/// Bytes of a systemd size ("38G", "512M", "0"; 1024-based like systemd), None for "infinity", Err if invalid.
pub fn size_bytes(value: &str) -> Result<Option<i64>, ()> {
    let s = text::strip(value);
    if s.to_lowercase() == "infinity" {
        return Ok(None);
    }
    let re = Regex::new(r"^(\d+(?:\.\d+)?)\s*([KMGT]?)$").unwrap();
    let up = s.to_uppercase();
    let Some(m) = re.captures(&up) else {
        return Err(());
    };
    let unit: f64 = match &m[2] {
        "" => 1.0,
        "K" => 1024.0,
        "M" => 1048576.0,
        "G" => GIB,
        _ => 1099511627776.0,
    };
    let n: f64 = m[1].parse().map_err(|_| ())?;
    Ok(Some((n * unit) as i64))
}

/// A size as systemd reads it: its suffixes are uppercase only ("48g" would be ignored, leaving no cap).
pub fn systemd_size(value: &str) -> String {
    let s = text::strip(value);
    if s.eq_ignore_ascii_case("infinity") {
        "infinity".into()
    } else {
        s.to_uppercase()
    }
}

pub fn load() -> Config {
    load_from(&config_path())
}

pub fn load_from(path: &Path) -> Config {
    let mut cfg: Obj = match json!({
        "llm": {"port": 8080, "unit": "local-ai-llm.service", "models_ini": "~/llm/models.ini",
                "default_model": "", "health": "/health",
                "memory_max": "38G", "memory_swap_max": "2G", "min_available_gb": 40},
        "comfy": {"port": 8188, "unit": "local-ai-comfy.service", "models_dir": "~/ComfyUI/models", "dir": "",
                  "health": "/system_stats",
                  "command": "~/ComfyUI/.venv/bin/python ~/ComfyUI/main.py --listen 127.0.0.1 --port 8188"},
        "firecrawl": {"enabled": false, "port": 3002, "dir": "~/firecrawl", "health": "/"},
        "pipelines": [],
        "run": {"watchdog_min_available_gb": 8, "watchdog_swap_growth_gb": 2},
        "gpu": {"lock": ""},
    }) {
        Value::Object(o) => o,
        _ => unreachable!(),
    };
    if path.exists() {
        for (k, v) in read_toml(path) {
            match (cfg.get_mut(&k), v) {
                (Some(Value::Object(dst)), Value::Object(src)) => {
                    for (kk, vv) in src {
                        dst.insert(kk, vv);
                    }
                }
                (_, v) => {
                    cfg.insert(k, v);
                }
            }
        }
    }
    let sec = |cfg: &Obj, s: &str| -> Obj {
        match cfg.get(s) {
            Some(Value::Object(o)) => o.clone(),
            _ => crash("TypeError", "'NoneType' object is not subscriptable"),
        }
    };
    let llm = sec(&cfg, "llm");
    let comfy = sec(&cfg, "comfy");
    let fc = sec(&cfg, "firecrawl");
    let get = |o: &Obj, k: &str| -> Value {
        o.get(k)
            .cloned()
            .unwrap_or_else(|| crash("KeyError", &text::quoted(k)))
    };
    // models_ini / models_dir / dir: ~ expanded when set (truthy), as Path objects.
    let path_key = |o: &Obj, k: &str| -> Option<PathBuf> {
        let v = o.get(k)?;
        if text::truthy(v) {
            Some(paths::path_of(&paths::expanduser(&text::show(v))))
        } else {
            None
        }
    };
    let mut mem = Vec::new();
    for key in ["memory_max", "memory_swap_max"] {
        let v = text::strip(&text::show(&get(&llm, key))).to_string();
        if size_bytes(&v).is_err() {
            die(
                &format!(
                    "{}: [llm] {key} = {} is not a systemd size (e.g. \"38G\", \"512M\", \"0\", \"infinity\")",
                    paths::normalize(&path.to_string_lossy()),
                    text::quoted(&v)
                ),
                2,
            );
        }
        mem.push(v);
    }
    let min_available_gb = match get(&llm, "min_available_gb") {
        v if text::as_f64(&v).is_some() => text::as_f64(&v).unwrap_or(0.0),
        Value::Bool(b) => f64::from(u8::from(b)),
        Value::String(s) => text::parse_float(&s).unwrap_or_else(|| {
            die(
                &format!(
                    "{}: [llm] min_available_gb must be a number of GiB (0 turns the check off)",
                    paths::normalize(&path.to_string_lossy())
                ),
                2,
            )
        }),
        _ => die(
            &format!(
                "{}: [llm] min_available_gb must be a number of GiB (0 turns the check off)",
                paths::normalize(&path.to_string_lossy())
            ),
            2,
        ),
    };

    let cfg_file = paths::normalize(&path.to_string_lossy());
    let number = |o: &Obj, section: &str, k: &str| -> f64 {
        match o.get(k) {
            Some(v) if text::as_f64(v).is_some() && !v.is_boolean() => {
                text::as_f64(v).unwrap_or(0.0)
            }
            Some(Value::String(s)) if text::parse_float(s).is_some() => {
                text::parse_float(s).unwrap_or(0.0)
            }
            _ => die(
                &format!("{cfg_file}: [{section}] {k} must be a number of GiB (0 turns it off)"),
                2,
            ),
        }
    };
    let table = |s: &str| -> Obj {
        match cfg.get(s) {
            Some(Value::Object(o)) => o.clone(),
            _ => die(&format!("{cfg_file}: [{s}] must be a table"), 2),
        }
    };
    let run_sec = table("run");
    let gpu_sec = table("gpu");
    let watchdog_min_available_gb = number(&run_sec, "run", "watchdog_min_available_gb");
    let watchdog_swap_growth_gb = number(&run_sec, "run", "watchdog_swap_growth_gb");
    let gpu_lock = match gpu_sec.get("lock") {
        Some(Value::String(s)) if !text::strip(s).is_empty() => {
            let p = PathBuf::from(paths::expanduser(text::strip(s)));
            if !p.is_absolute() {
                die(
                    &format!(
                        "{cfg_file}: [gpu] lock must be an absolute path (every caller must lock the same file)"
                    ),
                    2,
                );
            }
            Some(p)
        }
        Some(Value::String(_)) | None => None,
        Some(_) => die(
            &format!("{cfg_file}: [gpu] lock must be a file path (\"\" turns it off)"),
            2,
        ),
    };
    let comfy_command = text::show(&get(&comfy, "command")).replace('~', &home());
    let comfy_profiles = match comfy.get("profiles") {
        None => Obj::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => die(
            &format!("{cfg_file}: [comfy] profiles must be tables: [comfy.profiles.NAME]"),
            2,
        ),
    };

    let comfy_models = path_key(&comfy, "models_dir")
        .unwrap_or_else(|| crash("AttributeError", "'str' object has no attribute 'parent'"));
    let comfy_dir = path_key(&comfy, "dir").unwrap_or_else(|| match comfy_models.parent() {
        Some(p) if p.as_os_str().is_empty() => PathBuf::from("."),
        Some(p) => p.to_path_buf(),
        None => comfy_models.clone(),
    });
    let mut services = vec![
        Service {
            name: "llm".into(),
            unit: unit_of(&get(&llm, "unit")),
            unit_type_error: unit_type_error(&get(&llm, "unit")),
            port: text::show(&get(&llm, "port")),
            health: text::show(&get(&llm, "health")),
            desc: "llama.cpp router (llama-server --models-preset)",
        },
        Service {
            name: "comfy".into(),
            unit: unit_of(&get(&comfy, "unit")),
            unit_type_error: unit_type_error(&get(&comfy, "unit")),
            port: text::show(&get(&comfy, "port")),
            health: text::show(&get(&comfy, "health")),
            desc: "ComfyUI (image / video)",
        },
    ];
    if text::truthy(&get(&fc, "enabled")) {
        services.push(Service {
            name: "firecrawl".into(),
            unit: String::new(),
            unit_type_error: None,
            port: text::show(&get(&fc, "port")),
            health: text::show(&get(&fc, "health")),
            desc: "Firecrawl self-hosted (Docker Compose)",
        });
    }
    let default_model = get(&llm, "default_model");
    Config {
        services,
        models_ini: path_key(&llm, "models_ini"),
        comfy_models,
        comfy_dir,
        firecrawl_dir: path_key(&fc, "dir"),
        default_model,
        pipelines: cfg
            .get("pipelines")
            .cloned()
            .unwrap_or(Value::Array(vec![])),
        memory_max: mem[0].clone(),
        memory_swap_max: mem[1].clone(),
        min_available_gb,
        comfy_command,
        comfy_profiles,
        watchdog_min_available_gb,
        watchdog_swap_growth_gb,
        gpu_lock,
    }
}

/// `__read-config <file> <section> <key> <default>`: what install.sh needs from the config, ~ expanded.
/// Reads only that file (no defaults merged, no validation).
pub fn read_config_value(args: &[String]) -> i32 {
    let [file, section, key, default] = args else {
        eprintln!("usage: local-ai __read-config <file> <section> <key> <default>");
        return 2;
    };
    let cfg = read_toml(Path::new(file));
    let v = match cfg.get(section) {
        Some(Value::Object(o)) => o.get(key).cloned(),
        Some(_) => crash("AttributeError", "object has no attribute 'get'"),
        None => None,
    };
    let s = v.map(|v| text::show(&v)).unwrap_or_else(|| default.clone());
    crate::say!("{}", paths::expanduser(&s));
    0
}
