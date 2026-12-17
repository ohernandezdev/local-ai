//! ComfyUI launches with a test's own flags: `local-ai up comfy --profile NAME -- ARGS...`.
//!
//! The ComfyUI unit stays the same unit (so the LLM's `Conflicts=` and the desktop bar keep working). Its start
//! command is overridden by a runtime drop-in, `$XDG_RUNTIME_DIR/systemd/user/<unit>.d/local-ai-launch.conf`, which
//! appends the profile's and the command line's arguments to `[comfy] command` and can set a RAM cap. A plain
//! `local-ai up comfy` and `local-ai down comfy` remove it; being under /run, a reboot removes it too.

use crate::config::{Config, size_bytes};
use crate::text;
use crate::{die, system};
use serde_json::{Value, json};
use std::path::PathBuf;

pub const DROPIN: &str = "local-ai-launch.conf";
const MARK: &str = "# local-ai-launch: ";

/// What a non-default start adds to the ComfyUI unit.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub profile: Option<String>,
    pub args: Vec<String>,
    pub memory_max: Option<String>,
    pub memory_swap_max: Option<String>,
}

impl Launch {
    pub fn to_json(&self) -> Value {
        json!({"profile": self.profile, "args": self.args, "memory_max": self.memory_max,
               "memory_swap_max": self.memory_swap_max})
    }

    /// `profile dwd: --cache-ram 18 24` / `args: --cache-ram 18 24`, for the text status and messages.
    pub fn describe(&self) -> String {
        let mut s = match &self.profile {
            Some(p) => format!("profile {p}"),
            None => "args".to_string(),
        };
        if !self.args.is_empty() {
            s += &format!(": {}", text::shlex_join(&self.args));
        }
        if let Some(m) = &self.memory_max {
            s += &format!(" (RAM cap {m})");
        }
        s
    }
}

/// The directory systemd reads runtime drop-ins of a user unit from. `$LOCAL_AI_RUNTIME_UNIT_DIR` overrides it (tests).
pub fn dropin_path(unit: &str) -> PathBuf {
    let base = std::env::var("LOCAL_AI_RUNTIME_UNIT_DIR").unwrap_or_else(|_| {
        let rt = std::env::var("XDG_RUNTIME_DIR")
            .unwrap_or_else(|_| format!("/run/user/{}", system::getuid()));
        format!("{rt}/systemd/user")
    });
    PathBuf::from(base).join(format!("{unit}.d")).join(DROPIN)
}

/// Flags that would move ComfyUI off the port local-ai waits on.
const FORBIDDEN: [&str; 2] = ["--port", "--listen"];

/// The launch asked for, or None for the default start. Bad usage exits 2.
pub fn resolve(cfg: &Config, profile: Option<&str>, extra: &[String]) -> Option<Launch> {
    if profile.is_none() && extra.is_empty() {
        return None;
    }
    let mut l = Launch {
        profile: profile.map(String::from),
        args: vec![],
        memory_max: None,
        memory_swap_max: None,
    };
    if let Some(name) = profile {
        let Some(p) = cfg.comfy_profiles.get(name) else {
            let mut known: Vec<&String> = cfg.comfy_profiles.keys().collect();
            known.sort();
            let known = if known.is_empty() {
                "none configured: add [comfy.profiles.NAME] to the config".to_string()
            } else {
                known
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            die(
                &format!("unknown ComfyUI profile '{name}'. Profiles: {known}"),
                2,
            );
        };
        let Value::Object(p) = p else {
            die(
                &format!(
                    "[comfy.profiles.{name}] must be a table (args, memory_max, memory_swap_max)"
                ),
                2,
            );
        };
        for k in p.keys() {
            if !matches!(
                k.as_str(),
                "args" | "memory_max" | "memory_swap_max" | "description"
            ) {
                die(
                    &format!(
                        "[comfy.profiles.{name}] unknown key '{k}' (args, memory_max, memory_swap_max, description)"
                    ),
                    2,
                );
            }
        }
        match p.get("args") {
            None => {}
            Some(Value::Array(a)) if a.iter().all(Value::is_string) => {
                l.args = a
                    .iter()
                    .map(|v| {
                        let v = v.as_str().unwrap_or("");
                        // `~/x` and `--flag=~/x`
                        match v.split_once("=~") {
                            Some((flag, rest)) if flag.starts_with("--") => {
                                format!("{flag}={}", crate::paths::expanduser(&format!("~{rest}")))
                            }
                            _ => crate::paths::expanduser(v),
                        }
                    })
                    .collect();
            }
            Some(_) => die(
                &format!(
                    "[comfy.profiles.{name}] args must be a list of strings, e.g. [\"--cache-ram\", \"18\"]"
                ),
                2,
            ),
        }
        for key in ["memory_max", "memory_swap_max"] {
            let Some(v) = p.get(key) else { continue };
            let s = text::strip(&text::show(v)).to_string();
            if !v.is_string() || size_bytes(&s).is_err() {
                die(
                    &format!(
                        "[comfy.profiles.{name}] {key} = {} is not a systemd size (e.g. \"48G\", \"512M\", \"infinity\")",
                        text::quoted(&text::show(v))
                    ),
                    2,
                );
            }
            if key == "memory_max" {
                l.memory_max = Some(crate::config::systemd_size(&s));
            } else {
                l.memory_swap_max = Some(crate::config::systemd_size(&s));
            }
        }
    }
    // the unit runs in ComfyUI's directory, not the caller's: a relative path would point somewhere else
    if let Some(p) = relative_path(extra) {
        die(
            &format!(
                "'{p}' is a relative path, but ComfyUI does not run in your directory: give an absolute path"
            ),
            2,
        );
    }
    if let Some(p) = relative_path(&l.args) {
        die(
            &format!(
                "[comfy.profiles.{}] '{p}' is a relative path, but ComfyUI does not run in your directory: give an \
                 absolute path",
                l.profile.as_deref().unwrap_or("")
            ),
            2,
        );
    }
    l.args.extend(extra.iter().cloned());
    if let Err(e) = check_args(&l.args) {
        die(&e, 2);
    }
    Some(l)
}

impl Launch {
    /// The checks a launch read back from a file (`restore`) needs before it reaches the drop-in.
    pub fn check(&self) -> Result<(), String> {
        check_args(&self.args)?;
        for (k, v) in [
            ("memory_max", &self.memory_max),
            ("memory_swap_max", &self.memory_swap_max),
        ] {
            if let Some(v) = v
                && (v.chars().any(char::is_control) || size_bytes(v).is_err())
            {
                return Err(format!("{k} = {} is not a systemd size", text::quoted(v)));
            }
        }
        Ok(())
    }
}

/// ComfyUI flags whose value is a path.
const PATH_FLAGS: [&str; 9] = [
    "--tls-keyfile",
    "--tls-certfile",
    "--input-directory",
    "--output-directory",
    "--temp-directory",
    "--user-directory",
    "--base-directory",
    "--extra-model-paths-config",
    "--front-end-root",
];

/// The first value of a path flag (`--flag VALUE...` or `--flag=VALUE`) that is not absolute.
pub fn relative_path(args: &[String]) -> Option<String> {
    let mut in_path_flag = false;
    for a in args {
        if a.starts_with('-') {
            let (flag, inline) = match a.split_once('=') {
                Some((f, v)) => (f, Some(v)),
                None => (a.as_str(), None),
            };
            in_path_flag = PATH_FLAGS.contains(&flag);
            if in_path_flag
                && let Some(v) = inline
                && !v.starts_with('/')
            {
                return Some(v.to_string());
            }
            if inline.is_some() {
                in_path_flag = false;
            }
        } else if in_path_flag && !a.starts_with('/') {
            return Some(a.clone());
        }
    }
    None
}

/// Arguments a launch may not carry: a newline (it would end the ExecStart= line), or `--port` / `--listen`
/// (also abbreviated: ComfyUI's argparse takes unambiguous prefixes such as `--por`), which would move ComfyUI off
/// the port local-ai waits on.
pub fn check_args(args: &[String]) -> Result<(), String> {
    for a in args {
        if a.chars().any(char::is_control) {
            return Err(
                "a ComfyUI argument can't contain a newline or another control character".into(),
            );
        }
        let flag = a.split('=').next().unwrap_or("");
        if flag.len() >= 4
            && let Some(f) = FORBIDDEN.iter().find(|f| f.starts_with(flag))
        {
            return Err(format!(
                "{f} can't be changed per launch: local-ai waits for ComfyUI on [comfy] port. Change the config instead"
            ));
        }
    }
    Ok(())
}

/// One argument in systemd's command-line syntax: double-quoted, `\` and `"` escaped, `%` and `$` doubled.
pub fn systemd_quote(a: &str) -> String {
    let mut s = String::from("\"");
    for c in a.chars() {
        match c {
            '\\' => s.push_str("\\\\"),
            '"' => s.push_str("\\\""),
            '%' => s.push_str("%%"),
            '$' => s.push_str("$$"),
            _ => s.push(c),
        }
    }
    s.push('"');
    s
}

/// The drop-in file for a launch.
pub fn render(cfg: &Config, l: &Launch) -> String {
    let mut exec = cfg.comfy_command.clone();
    for a in &l.args {
        exec.push(' ');
        exec.push_str(&systemd_quote(a));
    }
    let mut s = format!(
        "# Written by `local-ai up comfy` for this start only; `local-ai up comfy` (no flags) or `local-ai down comfy`\n\
         # removes it, and so does a reboot (it lives under /run).\n\
         {MARK}{}\n[Service]\nExecStart=\nExecStart={exec}\n",
        text::dumps(&l.to_json())
    );
    if let Some(m) = &l.memory_max {
        s += &format!(
            "MemoryMax={}\nOOMScoreAdjust={}\n",
            crate::config::systemd_size(m),
            crate::config::OOM_SCORE_ADJ
        );
    }
    if let Some(m) = &l.memory_swap_max {
        s += &format!("MemorySwapMax={}\n", crate::config::systemd_size(m));
    }
    s
}

/// The launch recorded in the unit's drop-in, if there is one.
pub fn current(unit: &str) -> Option<Launch> {
    let text = std::fs::read_to_string(dropin_path(unit)).ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix(MARK))?;
    Launch::from_json(&serde_json::from_str(line).ok()?)
}

impl Launch {
    /// From the `launch` object of `status --json` (or the drop-in's record of it).
    pub fn from_json(v: &Value) -> Option<Launch> {
        v.as_object()?;
        let opt = |k: &str| v[k].as_str().map(String::from);
        Some(Launch {
            profile: opt("profile"),
            args: v["args"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            memory_max: opt("memory_max"),
            memory_swap_max: opt("memory_swap_max"),
        })
    }
}

/// Put the unit's drop-in in the state `want` asks for. Returns true when it changed (systemd was reloaded).
pub fn apply(cfg: &Config, unit: &str, want: Option<&Launch>) -> bool {
    let path = dropin_path(unit);
    let have = std::fs::read_to_string(&path).ok();
    let new = want.map(|l| render(cfg, l));
    if have == new {
        return false;
    }
    match &new {
        Some(body) => {
            if let Some(dir) = path.parent()
                && let Err(e) = std::fs::create_dir_all(dir)
            {
                die(&format!("cannot create {}: {e}", dir.display()), 1);
            }
            if let Err(e) = std::fs::write(&path, body) {
                die(&format!("cannot write {}: {e}", path.display()), 1);
            }
        }
        None => {
            let _ = std::fs::remove_file(&path);
            if let Some(dir) = path.parent() {
                let _ = std::fs::remove_dir(dir); // only when empty
            }
        }
    }
    if std::env::var_os("LOCAL_AI_SKIP_RELOAD").is_none() {
        let r = system::run(&["systemctl", "--user", "daemon-reload"], None);
        if r.code != 0 {
            die(
                &format!(
                    "systemctl --user daemon-reload failed: {}",
                    text::strip(&r.stdout)
                ),
                1,
            );
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_follows_systemd_syntax() {
        assert_eq!(systemd_quote("--cache-ram"), "\"--cache-ram\"");
        assert_eq!(systemd_quote("/a b/c"), "\"/a b/c\"");
        assert_eq!(systemd_quote("50%"), "\"50%%\"");
        assert_eq!(systemd_quote("$HOME"), "\"$$HOME\"");
        assert_eq!(systemd_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    #[test]
    fn describe_names_profile_args_and_cap() {
        let l = Launch {
            profile: Some("lowram".into()),
            args: vec!["--cache-ram".into(), "18".into(), "24".into()],
            memory_max: Some("48G".into()),
            memory_swap_max: None,
        };
        assert_eq!(
            l.describe(),
            "profile lowram: --cache-ram 18 24 (RAM cap 48G)"
        );
        let l = Launch {
            profile: None,
            args: vec!["--input-directory".into(), "/w/in put".into()],
            memory_max: None,
            memory_swap_max: None,
        };
        assert_eq!(l.describe(), "args: --input-directory '/w/in put'");
    }

    #[test]
    fn a_restored_launch_needs_real_sizes() {
        let mut l = Launch {
            profile: None,
            args: vec![],
            memory_max: Some("48G".into()),
            memory_swap_max: None,
        };
        assert!(l.check().is_ok());
        l.memory_max = Some("48G\nExecStartPre=/bin/true".into());
        assert!(l.check().is_err());
        l.memory_max = Some("48 G".into());
        assert!(l.check().is_ok() == size_bytes("48 G").is_ok());
        l.memory_swap_max = Some("lots".into());
        assert!(l.check().is_err());
    }

    #[test]
    fn relative_values_of_path_flags() {
        let v = |a: &[&str]| relative_path(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(v(&["--output-directory", "raw"]).as_deref(), Some("raw"));
        assert_eq!(v(&["--input-directory=./in"]).as_deref(), Some("./in"));
        assert_eq!(
            v(&["--extra-model-paths-config", "/a.yaml", "b.yaml"]).as_deref(),
            Some("b.yaml")
        );
        assert_eq!(v(&["--cache-ram", "18", "24"]), None);
        assert_eq!(
            v(&["--output-directory", "/w/raw", "--cache-ram", "18"]),
            None
        );
        assert_eq!(v(&["--input-directory=/w/in", "auto"]), None);
        assert_eq!(v(&["--tls-keyfile", "key.pem"]).as_deref(), Some("key.pem"));
    }

    #[test]
    fn port_and_listen_are_refused_even_abbreviated() {
        let v = |a: &[&str]| check_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        for bad in [
            &["--port", "1"][..],
            &["--por", "1"],
            &["--listen=0.0.0.0"],
            &["--liste"],
            &["a\nb"],
            &["a\rb"],
            &["a\0b"],
        ] {
            assert!(v(bad).is_err(), "{bad:?}");
        }
        for ok in [
            &["--cache-ram", "18"][..],
            &["--l"],
            &["--preview-method", "auto"],
            &["--"],
            &["-p"],
        ] {
            assert!(v(ok).is_ok(), "{ok:?}");
        }
    }
}
