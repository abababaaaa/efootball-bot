//! One active region per process. Reload the region-specific path on each switch.
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::RwLock,
};

#[derive(Debug, Clone)]
pub struct LexiconOverrides {
    pub version: u32,
    pub phrase_aliases: BTreeMap<String, String>,
    pub never_rewrite: Vec<String>,
}

impl Default for LexiconOverrides {
    fn default() -> Self {
        Self {
            version: 1,
            phrase_aliases: BTreeMap::new(),
            never_rewrite: Vec::new(),
        }
    }
}

static ACTIVE: RwLock<Option<(PathBuf, LexiconOverrides)>> = RwLock::new(None);

pub fn template_json() -> &'static str {
    r#"{
  "version": 1,
  "phrase_aliases": {},
  "never_rewrite": []
}
"#
}

pub fn reset_to_default() {
    *ACTIVE.write().unwrap() = None;
}

/// 后台验证不改动当前会话。只有开始新会话时才激活已验签的数据。
pub fn parse_managed(data: &str) -> Result<LexiconOverrides, String> {
    let rules = parse(data)?;
    if rules.phrase_aliases.len() + rules.never_rewrite.len() > 1024
        || rules.phrase_aliases.iter().any(|(a,b)| a.len() > 256 || b.is_empty() || b.len() > 256)
        || rules.never_rewrite.iter().any(|word| word.len() > 256)
    {
        return Err("托管词表超过规则数量或长度限制".into());
    }
    Ok(rules)
}

pub fn activate_managed(rules: LexiconOverrides) {
    *ACTIVE.write().unwrap() = Some((PathBuf::new(), rules));
}

/// Count alias entries. A failed edit keeps the last good rules only for the same path.
pub fn reload_from_file(path: &Path) -> Result<usize, String> {
    let result = match fs::read_to_string(path) {
        Ok(data) => parse(&data),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            reset_to_default();
            return Ok(0);
        }
        Err(e) => Err(e.to_string()),
    };
    let mut active = ACTIVE.write().unwrap();
    match result {
        Ok(config) => {
            let count = config.phrase_aliases.len();
            *active = Some((path.to_owned(), config));
            Ok(count)
        }
        Err(e) => {
            if active.as_ref().is_some_and(|(old, _)| old != path) {
                *active = None;
            }
            Err(format!("{}: {e}", path.display()))
        }
    }
}

pub fn apply_overrides(text: &str) -> String {
    rewrite(text).unwrap_or_else(|| text.to_owned())
}

pub(crate) fn apply_overrides_owned(text: String) -> String {
    rewrite(&text).unwrap_or(text)
}

// Protect the entire input. Match left to right, longest first, without cascading.
fn rewrite(text: &str) -> Option<String> {
    let active = ACTIVE.read().unwrap();
    let (_, config) = active.as_ref()?;
    if config.phrase_aliases.is_empty() || config.never_rewrite.iter().any(|w| text.contains(w)) {
        return None;
    }
    let mut out = String::new();
    let mut start = 0;
    for (i, _) in text.char_indices() {
        if i < start {
            continue;
        }
        if let Some((from, to)) = config
            .phrase_aliases
            .iter()
            .filter(|(k, _)| text[i..].starts_with(k.as_str()))
            .max_by_key(|(k, _)| k.len())
        {
            out.push_str(&text[start..i]);
            out.push_str(to);
            start = i + from.len();
        }
    }
    if start == 0 {
        return None;
    }
    out.push_str(&text[start..]);
    Some(out)
}

// Fixed-schema JSON reader for this dependency-free crate.
struct Json<'a>(&'a str);

impl Json<'_> {
    fn take(&mut self, c: char) -> bool {
        self.0 = self.0.trim_start_matches([' ', '\n', '\r', '\t']);
        if let Some(rest) = self.0.strip_prefix(c) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        self.take(c)
            .then_some(())
            .ok_or_else(|| format!("expected {c}"))
    }

    fn next(&mut self) -> Result<char, String> {
        let c = self.0.chars().next().ok_or("unexpected end of JSON")?;
        self.0 = &self.0[c.len_utf8()..];
        Ok(c)
    }

    fn hex(&mut self) -> Result<u32, String> {
        let mut n = 0;
        for _ in 0..4 {
            n = n * 16 + self.next()?.to_digit(16).ok_or("invalid Unicode escape")?;
        }
        Ok(n)
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut s = String::new();
        loop {
            s.push(match self.next()? {
                '"' => return Ok(s),
                '\\' => match self.next()? {
                    c @ ('"' | '/' | '\\') => c,
                    'b' => '\x08',
                    'f' => '\x0c',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let mut n = self.hex()?;
                        if (0xd800..=0xdbff).contains(&n) {
                            if self.next()? != '\\' || self.next()? != 'u' {
                                return Err("missing low surrogate".into());
                            }
                            let low = self.hex()?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err("invalid low surrogate".into());
                            }
                            n = 0x10000 + (n - 0xd800) * 1024 + low - 0xdc00;
                        }
                        char::from_u32(n).ok_or("invalid Unicode")?
                    }
                    _ => return Err("invalid escape".into()),
                },
                c if c < ' ' => return Err("unescaped control character".into()),
                c => c,
            });
        }
    }

    fn items(
        &mut self,
        open: char,
        close: char,
        mut read: impl FnMut(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        self.expect(open)?;
        if self.take(close) {
            return Ok(());
        }
        loop {
            read(self)?;
            if self.take(close) {
                return Ok(());
            }
            self.expect(',')?;
        }
    }
}

fn parse(data: &str) -> Result<LexiconOverrides, String> {
    let mut j = Json(data.trim_start_matches('\u{feff}'));
    let mut config = LexiconOverrides::default();
    let mut seen = std::collections::BTreeSet::new();
    j.items('{', '}', |j| {
        let field = j.string()?;
        if !seen.insert(field.clone()) {
            return Err(format!("duplicate field {field}"));
        }
        j.expect(':')?;
        match field.as_str() {
            "version" => j.expect('1'),
            "phrase_aliases" => j.items('{', '}', |j| {
                let key = j.string()?;
                j.expect(':')?;
                if key.is_empty() || config.phrase_aliases.insert(key, j.string()?).is_some() {
                    return Err("empty or duplicate alias".into());
                }
                Ok(())
            }),
            "never_rewrite" => j.items('[', ']', |j| {
                let word = j.string()?;
                if word.is_empty() {
                    return Err("empty protected word".into());
                }
                config.never_rewrite.push(word);
                Ok(())
            }),
            _ => Err(format!("unknown field {field}")),
        }
    })?;
    if !j.0.trim_matches([' ', '\n', '\r', '\t']).is_empty() {
        return Err("trailing JSON".into());
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_and_defaults() {
        for data in [template_json(), "{}"] {
            let config = parse(data).unwrap();
            assert_eq!(config.version, 1);
            assert!(config.phrase_aliases.is_empty() && config.never_rewrite.is_empty());
        }
        assert!(parse(r#"{"phrase_aliases":{"":"x"}}"#).is_err());
    }

    #[test]
    fn regional_reload_and_reset() {
        let path = std::env::temp_dir().join(format!("ebot-lex-{}.json", std::process::id()));
        let other = path.with_extension("other");
        let data = r#"{"phrase_aliases":{"lexprobe":"fixed","lexprobe2":"long","fixed":"cascade"},"never_rewrite":["keep"]}"#;
        fs::write(&path, data).unwrap();
        assert_eq!(reload_from_file(&path), Ok(3));
        assert_eq!(crate::ocr::normalize("LEX PROBE!"), "fixed");
        assert_eq!(apply_overrides("lexprobe2"), "long");
        assert_eq!(apply_overrides("keeplexprobe"), "keeplexprobe");
        fs::write(&path, "{").unwrap();
        assert!(reload_from_file(&path).is_err());
        assert_eq!(apply_overrides("lexprobe"), "fixed");
        reset_to_default();
        assert_eq!(apply_overrides("lexprobe"), "lexprobe");
        fs::write(&other, data).unwrap();
        reload_from_file(&other).unwrap();
        assert!(reload_from_file(&path).is_err());
        assert_eq!(apply_overrides("lexprobe"), "lexprobe");
        fs::remove_file(&path).unwrap();
        reload_from_file(&other).unwrap();
        assert_eq!(reload_from_file(&path), Ok(0));
        assert_eq!(apply_overrides("lexprobe"), "lexprobe");
        fs::remove_file(other).unwrap();
    }
}
