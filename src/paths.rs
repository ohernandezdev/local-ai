//! Path helpers with the semantics the CLI has always had: `~` expansion, base names, non-strict realpath.

use std::path::{Path, PathBuf};

/// Last path component ("dir/" -> "dir", "." components ignored).
pub fn basename(s: &str) -> String {
    s.split('/')
        .rfind(|p| !p.is_empty() && *p != ".")
        .unwrap_or("")
        .to_string()
}

/// The text of a path the way the CLI has always shown it: repeated and trailing slashes and "." components
/// dropped, "" -> "." (a leading "//" is kept, POSIX gives it a meaning of its own).
pub fn normalize(s: &str) -> String {
    if s.is_empty() {
        return ".".into();
    }
    let root = if s.starts_with("//") && !s.starts_with("///") {
        "//"
    } else if s.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = s
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let joined = format!("{root}{}", parts.join("/"));
    if joined.is_empty() {
        ".".into()
    } else {
        joined
    }
}

/// The file suffix the CLI filters model files by: leading dots are not a suffix ("..pt" has none),
/// "a." has ".".
pub fn suffix(name: &str) -> &str {
    let n = name.trim_start_matches('.');
    match n.rfind('.') {
        Some(i) => &n[i..],
        None => "",
    }
}

/// A path from config text: an empty string is the current directory.
pub fn path_of(s: &str) -> PathBuf {
    if s.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(s)
    }
}

/// Non-strict realpath: resolves symlinks of the components that exist, keeps the rest lexically.
pub fn realpath(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    let mut out = PathBuf::from("/");
    let mut pending: Vec<String> = abs
        .to_string_lossy()
        .split('/')
        .filter(|c| !c.is_empty())
        .rev()
        .map(String::from)
        .collect();
    let mut hops = 0;
    while let Some(c) = pending.pop() {
        match c.as_str() {
            "." => {}
            ".." => {
                out.pop();
            }
            _ => {
                let next = out.join(&c);
                match std::fs::read_link(&next) {
                    Ok(target) if hops < 40 => {
                        hops += 1;
                        if target.is_absolute() {
                            out = PathBuf::from("/");
                        }
                        for part in target
                            .to_string_lossy()
                            .split('/')
                            .filter(|x| !x.is_empty())
                            .rev()
                        {
                            pending.push(part.to_string());
                        }
                    }
                    _ => out = next,
                }
            }
        }
    }
    out
}

/// `~` and `~user` expansion (HOME first, then the passwd database).
pub fn expanduser(s: &str) -> String {
    if !s.starts_with('~') {
        return s.to_string();
    }
    let i = s[1..].find('/').map(|x| x + 1).unwrap_or(s.len());
    let home = if i == 1 {
        match std::env::var("HOME") {
            Ok(h) => Some(h),
            Err(_) => crate::system::passwd_home(None),
        }
    } else {
        crate::system::passwd_home(Some(&s[1..i]))
    };
    match home {
        None => s.to_string(),
        Some(h) => {
            let h = h.trim_end_matches('/');
            let r = format!("{h}{}", &s[i..]);
            if r.is_empty() { "/".into() } else { r }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_and_expanduser() {
        assert_eq!(basename("/usr/bin/llama-server"), "llama-server");
        assert_eq!(basename("dir/"), "dir");
        assert_eq!(basename("a/./"), "a");
        assert_eq!(expanduser("/abs/~x"), "/abs/~x");
        assert_eq!(normalize("./fx//bad.toml/"), "fx/bad.toml");
        assert_eq!(normalize("/a/./b"), "/a/b");
        assert_eq!(normalize(""), ".");
        for (n, want) in [
            ("..pt", ""),
            ("...gguf", ""),
            ("a..pt", ".pt"),
            ("a.", "."),
            (".pt", ""),
            ("x.pt.", "."),
        ] {
            assert_eq!(suffix(n), want, "{n}");
        }
    }
}
