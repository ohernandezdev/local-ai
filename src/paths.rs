//! Path helpers with the semantics the CLI has always had: `~` expansion, base names, non-strict realpath.

use std::path::{Path, PathBuf};

/// Last path component ("dir/" -> "dir", "." components ignored).
pub fn basename(s: &str) -> String {
    s.split('/')
        .rfind(|p| !p.is_empty() && *p != ".")
        .unwrap_or("")
        .to_string()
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
    }
}
