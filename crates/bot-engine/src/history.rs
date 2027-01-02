use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const VERSION: u64 = 1;
const KEYS: usize = 256;
const WINDOW: usize = 32;
const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct History {
    path: Option<PathBuf>,
    dirty: bool,
    // Oldest update first. Reads never change eviction order.
    entries: VecDeque<Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    module: String,
    page: String,
    action: String,
    samples: VecDeque<(bool, u64)>,
}

impl History {
    pub fn load(path: PathBuf) -> Self {
        let mut history = Self::default();
        let mut bytes = Vec::new();
        match File::open(&path) {
            Ok(file) => {
                if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
                    || bytes.len() as u64 > MAX_BYTES
                {
                    return history;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return history,
        }
        history.path = Some(path);
        let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return history;
        };
        // Never overwrite another version or a file we could not safely read.
        if doc["version"].as_u64() != Some(VERSION) {
            return Self::default();
        }
        if let Some(rows) = doc["entries"].as_array() {
            for row in rows {
                if let Ok(entry) = Entry::deserialize(row) {
                    for (success, ms) in entry.samples.into_iter().rev().take(WINDOW).rev() {
                        history.record(&entry.module, &entry.page, &entry.action, success, ms);
                    }
                }
            }
        }
        history.dirty = false;
        history
    }

    pub fn save(&mut self) -> io::Result<()> {
        let Some(path) = self.path.as_deref().filter(|_| self.dirty) else {
            return Ok(());
        };
        #[derive(Serialize)]
        struct Snapshot<'a> {
            version: u64,
            entries: &'a VecDeque<Entry>,
        }
        let bytes = serde_json::to_vec(&Snapshot {
            version: VERSION,
            entries: &self.entries,
        })?;
        replace(path, &bytes)?;
        self.dirty = false;
        Ok(())
    }

    fn index(&self, module: &str, page: &str, action: &str) -> Option<usize> {
        self.entries.iter().rposition(|e| {
            e.module == module && e.page == page && e.action == action
        })
    }

    pub fn record(&mut self, module: &str, page: &str, action: &str, success: bool, elapsed_ms: u64) {
        if [module, page, action].iter().any(|s| s.len() > 256 || s.trim().is_empty()) {
            return;
        }
        let mut entry = match self.index(module, page, action) {
            Some(i) => self.entries.remove(i).unwrap(),
            None => Entry {
                module: module.into(),
                page: page.into(),
                action: action.into(),
                samples: VecDeque::with_capacity(WINDOW),
            },
        };
        if entry.samples.len() == WINDOW {
            entry.samples.pop_front();
        }
        entry.samples.push_back((success, elapsed_ms.min(2000)));
        if self.entries.len() == KEYS {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
        self.dirty = true;
    }

    pub fn estimate(&self, module: &str, page: &str, action: &str) -> (i32, u64) {
        let Some(i) = self.index(module, page, action) else {
            return (0, 900);
        };
        let samples = &self.entries[i].samples;
        let mut delays = [0; WINDOW];
        let mut wins = 0;
        for &(success, ms) in samples {
            if success {
                delays[wins] = ms;
                wins += 1;
            }
        }
        // Four virtual wins and four losses shrink sparse scores toward zero.
        let n = samples.len() as i32;
        let score = 20 * (2 * wins as i32 - n) / (n + 8);
        if wins == 0 {
            return (score, 900);
        }
        // Successful p75 plus headroom, blended with four default waits.
        delays[..wins].sort_unstable();
        let target = (delays[(3 * wins - 1) / 4] + 150).clamp(500, 2000);
        let count = wins as u64;
        (score, (target * count + 900 * 4) / (count + 4))
    }
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    for _ in 0..16 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".history-{}-{id}.tmp", std::process::id()));
        if tmp == path {
            continue;
        }
        let mut file = match File::options().create_new(true).write(true).open(&tmp) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let result = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(e) = result.and_then(|_| fs::rename(&tmp, path)) {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        return Ok(());
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_and_smoothed() {
        let mut h = History::default();
        h.record("m", "p", "a", true, u64::MAX);
        assert_eq!(h.estimate("m", "p", "a"), (2, 1120));
        for key in [("x", "p", "a"), ("m", "x", "a"), ("m", "p", "x")] {
            assert_eq!(h.estimate(key.0, key.1, key.2), (0, 900));
        }
        h.record("m", "p", "a", false, 0);
        assert_eq!(h.estimate("m", "p", "a"), (0, 1120));
        h.save().unwrap();
    }

    #[test]
    fn keeps_recent_samples_and_keys() {
        let mut h = History::default();
        for i in 0..KEYS {
            h.record("m", "p", &i.to_string(), true, 0);
        }
        for _ in 0..WINDOW {
            h.record("m", "p", "0", false, u64::MAX);
        }
        h.record("m", "p", "new", true, 0);
        assert_eq!(h.entries.len(), KEYS);
        assert_eq!(h.estimate("m", "p", "0"), (-16, 900));
        assert_eq!(h.estimate("m", "p", "1"), (0, 900));
    }

    #[test]
    fn persistence_and_recovery() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("ebot-history-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&dir)?;
        let path = dir.join("history.json");
        let mut h = History::load(path.clone());
        h.save()?;
        h.record("m", "p", "a", true, 100);
        assert!(!path.exists());
        fs::create_dir(&path)?;
        assert!(h.save().is_err());
        fs::remove_dir(&path)?;
        h.save()?;
        assert_eq!(History::load(path.clone()).estimate("m", "p", "a"), (2, 820));
        fs::write(&path, "{")?;
        h.save()?;
        assert_eq!(fs::read_to_string(&path)?, "{");
        let mut h = History::load(path.clone());
        assert_eq!(h.estimate("m", "p", "a"), (0, 900));
        h.record("m", "p", "a", false, 10);
        h.save()?;
        assert_eq!(History::load(path.clone()).estimate("m", "p", "a"), (-2, 900));
        fs::write(&path, r#"{"version":2,"entries":[]}"#)?;
        assert!(History::load(path.clone()).path.is_none());
        File::create(&path)?.set_len(MAX_BYTES + 1)?;
        assert!(History::load(path.clone()).path.is_none());
        fs::remove_file(path)?;
        fs::remove_dir(dir)
    }
}
