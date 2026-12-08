//! Text and number formatting. The CLI's output formats are a contract that scripts and agents parse, so these
//! helpers pin them down exactly: shortest round-trip floats with a forced `.0` and `e+16`/`e-05` exponents, JSON with
//! `": "`/`", "` separators and raw UTF-8, `None`/`True`/`False` for null and booleans in text, banker's rounding,
//! `%g`, code-point padding and slicing, and the whitespace/line-break sets used to split command output.

use serde_json::{Map, Value};

pub type Obj = Map<String, Value>;

/// Prefix of the tagged string that stands for an inf/nan float (see `float_value`).
const NONFINITE: &str = "\u{0}float:";

/// Float text: shortest round-trip digits, exponent form outside 1e-4 <= |x| < 1e16.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.into();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.into();
    }
    let s = format!("{x:e}");
    let (mant, exp) = s.split_once('e').expect("LowerExp always has an exponent");
    let exp: i32 = exp.parse().expect("LowerExp exponent is an integer");
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(char::is_ascii_digit).collect();
    let n = digits.len() as i32;
    let decpt = exp + 1;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if -4 < decpt && decpt <= 16 {
        if decpt <= 0 {
            out.push_str("0.");
            out.push_str(&"0".repeat((-decpt) as usize));
            out.push_str(&digits);
        } else if decpt >= n {
            out.push_str(&digits);
            out.push_str(&"0".repeat((decpt - n) as usize));
            out.push_str(".0");
        } else {
            out.push_str(&digits[..decpt as usize]);
            out.push('.');
            out.push_str(&digits[decpt as usize..]);
        }
    } else {
        out.push_str(&digits[..1]);
        if n > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        out.push_str(&format!("e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs()));
    }
    out
}

/// `%g` (6 significant digits, trailing zeros stripped).
pub fn fmt_g(x: f64) -> String {
    if !x.is_finite() {
        return float_repr(x);
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let e_form = format!("{x:.5e}");
    let (mant, exp) = e_form.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let strip = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if (-4..6).contains(&exp) {
        strip(&format!("{:.*}", (5 - exp) as usize, x))
    } else {
        format!(
            "{}e{}{:02}",
            strip(mant),
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    }
}

/// Fixed-point with `prec` decimals; `inf`/`nan` spelled out.
pub fn fmt_f(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.into();
    }
    format!("{x:.prec$}")
}

/// Round to `ndigits` decimals, correctly rounded through the decimal string.
pub fn round_to(x: f64, ndigits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.ndigits$}").parse().unwrap_or(x)
}

/// Banker's rounding to an integer.
pub fn round_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// Parse a float: surrounding whitespace allowed, `nan`/`inf`/`infinity` in any case.
pub fn parse_float(s: &str) -> Option<f64> {
    let t = strip(s);
    if t.is_empty() || t.contains(char::is_whitespace) {
        return None;
    }
    let b = t.as_bytes();
    for (k, c) in b.iter().enumerate() {
        if *c == b'_'
            && !(k > 0 && k + 1 < b.len() && b[k - 1].is_ascii_digit() && b[k + 1].is_ascii_digit())
        {
            return None;
        }
    }
    t.replace('_', "").parse::<f64>().ok()
}

/// Whitespace for strip/split: Unicode whitespace plus the ASCII separators 0x1c-0x1f.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// Split on runs of whitespace.
pub fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|x| !x.is_empty()).collect()
}

/// Split on every line break (\n, \r\n, \r, \v, \f, 0x1c-0x1e, NEL, LS, PS).
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let brk = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if brk {
            out.push(&s[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' && matches!(it.peek(), Some((_, '\n'))) {
                it.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `s[:n]` / `s[-n:]` style slicing by code points (a negative bound counts from the end).
pub fn head(s: &str, n: i64) -> String {
    let len = s.chars().count() as i64;
    let n = if n < 0 { (len + n).max(0) } else { n.min(len) };
    s.chars().take(n as usize).collect()
}

pub fn tail(s: &str, n: usize) -> String {
    let len = s.chars().count();
    s.chars().skip(len.saturating_sub(n)).collect()
}

pub fn skip(s: &str, n: usize) -> String {
    s.chars().skip(n).collect()
}

/// Left/right padding counted in code points.
pub fn ljust(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(w - n))
    }
}

pub fn rjust(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n >= w {
        s.to_string()
    } else {
        format!("{}{s}", " ".repeat(w - n))
    }
}

/// Truthiness: null, false, 0, "", [] and {} are false.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A JSON number (int or float) or a boolean as a float.
pub fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) if s.starts_with(NONFINITE) => s[NONFINITE.len()..].parse().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

pub fn num_str(n: &serde_json::Number) -> String {
    if n.is_f64() {
        float_repr(n.as_f64().unwrap_or(0.0))
    } else {
        n.to_string()
    }
}

/// Text form of a value: strings raw, everything else as `repr`.
pub fn show(v: &Value) -> String {
    match v {
        Value::String(s) if s.starts_with(NONFINITE) => s[NONFINITE.len()..].to_string(),
        Value::String(s) => s.clone(),
        _ => repr(v),
    }
}

/// Python type name of a JSON value, for error messages.
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(s) if s.starts_with(NONFINITE) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Iterate a value the way a `for` loop does: list items, dict keys, string characters; anything else is a
/// TypeError (exit 1).
pub fn iterate(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Object(o) => o.keys().map(|k| Value::String(k.clone())).collect(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        other => crate::crash(
            "TypeError",
            &format!("'{}' object is not iterable", type_name(other)),
        ),
    }
}

/// `v.get(k)` on something that must be a dict (AttributeError otherwise).
pub fn dict_get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(k),
        other => crate::crash(
            "AttributeError",
            &format!("'{}' object has no attribute 'get'", type_name(other)),
        ),
    }
}

/// `len(v)`.
pub fn len_of(v: &Value) -> usize {
    match v {
        Value::Array(a) => a.len(),
        Value::Object(o) => o.len(),
        Value::String(s) => s.chars().count(),
        other => crate::crash(
            "TypeError",
            &format!("object of type '{}' has no len()", type_name(other)),
        ),
    }
}

/// A value under a width spec (`{v:<8}`): booleans print as 1/0, None and containers cannot be formatted.
pub fn spec(v: &Value) -> String {
    match v {
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Null | Value::Array(_) | Value::Object(_) => {
            let t = match v {
                Value::Null => "NoneType",
                Value::Array(_) => "list",
                _ => "dict",
            };
            crate::crash(
                "TypeError",
                &format!("unsupported format string passed to {t}.__format__"),
            )
        }
        other => show(other),
    }
}

/// Literal form: None/True/False, quoted strings, [a, b] and {'k': v}.
pub fn repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) => num_str(n),
        Value::String(s) if s.starts_with(NONFINITE) => s[NONFINITE.len()..].to_string(),
        Value::String(s) => quoted(s),
        Value::Array(a) => format!("[{}]", a.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", quoted(k), repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// A quoted string literal (single quotes unless the text has one and no double quote).
pub fn quoted(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_num(n: &serde_json::Number) -> String {
    if n.is_f64() {
        let f = n.as_f64().unwrap_or(0.0);
        if f.is_nan() {
            "NaN".into()
        } else if f.is_infinite() {
            if f > 0.0 { "Infinity" } else { "-Infinity" }.into()
        } else {
            float_repr(f)
        }
    } else {
        n.to_string()
    }
}

fn dump_into(v: &Value, indent: Option<usize>, level: usize, out: &mut String) {
    let nl = |out: &mut String, lvl: usize| {
        if let Some(i) = indent {
            out.push('\n');
            out.push_str(&" ".repeat(i * lvl));
        }
    };
    let sep = if indent.is_some() { "," } else { ", " };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&json_num(n)),
        Value::String(s) if s.starts_with(NONFINITE) => out.push_str(match &s[NONFINITE.len()..] {
            "inf" => "Infinity",
            "-inf" => "-Infinity",
            _ => "NaN",
        }),
        Value::String(s) => json_str(s, out),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                nl(out, level + 1);
                dump_into(x, indent, level + 1, out);
            }
            nl(out, level);
            out.push(']');
        }
        Value::Object(o) => {
            if o.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                nl(out, level + 1);
                json_str(k, out);
                out.push_str(": ");
                dump_into(x, indent, level + 1, out);
            }
            nl(out, level);
            out.push('}');
        }
    }
}

/// Indented JSON (2 spaces), raw UTF-8.
pub fn dumps_pretty(v: &Value) -> String {
    let mut s = String::new();
    dump_into(v, Some(2), 0, &mut s);
    s
}

/// One-line JSON with ", " and ": " separators (the NDJSON events).
pub fn dumps(v: &Value) -> String {
    let mut s = String::new();
    dump_into(v, None, 0, &mut s);
    s
}

/// A float that keeps its float type in JSON (`1.0`, not `1`). JSON numbers cannot hold inf/nan, so those become a
/// tagged string that the printers write as `Infinity`/`NaN` (JSON) or `inf`/`nan` (text).
pub fn float_value(x: f64) -> Value {
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or_else(|| Value::String(format!("{NONFINITE}{}", float_repr(x))))
}

/// Shell-quote one word.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if s.chars().all(safe) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

pub fn shlex_join(args: &[String]) -> String {
    args.iter()
        .map(|a| shlex_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replace the first occurrence.
pub fn replace_once(s: &str, old: &str, new: &str) -> String {
    s.replacen(old, new, 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn float_repr_is_shortest_with_exponent_rules() {
        let cases = [
            (44.98, "44.98"),
            (27.0, "27.0"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e16, "1.5e+16"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.2345e-7, "1.2345e-07"),
            (-2.5, "-2.5"),
            (123456789.125, "123456789.125"),
            (1e300, "1e+300"),
        ];
        for (x, want) in cases {
            assert_eq!(float_repr(x), want, "{x}");
        }
    }

    #[test]
    fn fmt_g_six_significant_digits() {
        for (x, want) in [
            (40.0, "40"),
            (100000.0, "100000"),
            (1e6, "1e+06"),
            (0.5, "0.5"),
            (1.25e-5, "1.25e-05"),
        ] {
            assert_eq!(fmt_g(x), want);
        }
    }

    #[test]
    fn rounding_is_bankers() {
        assert_eq!(round_to(74.24999, 1), 74.2);
        assert_eq!(round_to(0.25, 1), 0.2);
        assert_eq!(round_int(2.5), 2);
        assert_eq!(round_int(3.5), 4);
        assert_eq!(round_int(35.97), 36);
    }

    #[test]
    fn json_separators_and_escapes() {
        let v = json!({"a": 1, "b": [1.0, "x\u{1}\"é"], "c": {}, "d": [], "e": null, "f": true});
        assert_eq!(
            dumps_pretty(&v),
            "{\n  \"a\": 1,\n  \"b\": [\n    1.0,\n    \"x\\u0001\\\"é\"\n  ],\n  \"c\": {},\n  \"d\": [],\n  \"e\": null,\n  \"f\": true\n}"
        );
        assert_eq!(
            dumps(&v),
            "{\"a\": 1, \"b\": [1.0, \"x\\u0001\\\"é\"], \"c\": {}, \"d\": [], \"e\": null, \"f\": true}"
        );
    }

    #[test]
    fn show_and_repr() {
        assert_eq!(show(&json!(null)), "None");
        assert_eq!(show(&json!(15.0)), "15.0");
        assert_eq!(repr(&json!(["a", 1, true])), "['a', 1, True]");
        assert_eq!(quoted("it's"), "\"it's\"");
        assert_eq!(shlex_quote("a b"), "'a b'");
        assert_eq!(shlex_quote("--x=1"), "--x=1");
        assert_eq!(splitlines("a\r\nb\nc\rd\n"), vec!["a", "b", "c", "d"]);
        assert_eq!(head("abcdef", -1), "abcde");
        assert_eq!(tail("abcdef", 2), "ef");
    }
}
