//! 更新前后共用的版本范围、一次性提示和更新说明解析。
use bot_sys::update::{is_newer, UpdateInfo};
use std::{fs, path::Path};

static HISTORY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use std::io::Read;
    let data = include_bytes!(concat!(env!("OUT_DIR"), "/embedded/history.deflate"));
    let mut text = String::new();
    flate2::read::DeflateDecoder::new(&data[..])
        .read_to_string(&mut text)
        .expect("embedded changelog");
    text
});
const RECEIPT: &str = "installed-update.json";

pub struct Installed {
    pub from: Option<String>,
    pub date: Option<String>,
    pub body: String,
}

/// 仅在替换成功后写入，和即将清理的下载临时目录分开。
pub fn record(exe: &Path, info: &UpdateInfo) {
    if let Some(parent) = exe.parent() {
        let dir = parent.join("data-beta");
        let _ = fs::create_dir_all(&dir);
        let data = serde_json::json!({
            "from": crate::APP_VERSION, "to": info.version,
            "date": info.published_at, "body": info.body
        });
        let _ = fs::write(dir.join(RECEIPT), data.to_string());
    }
}

pub fn startup(root: &Path, current: &str, updated: bool) -> Option<Installed> {
    let dir = root.join("data-beta");
    let _ = fs::create_dir_all(&dir);
    let seen = dir.join("last-started-version.txt");
    let previous = fs::read_to_string(&seen).ok();
    if previous.as_deref() == Some(current) {
        return None;
    }
    let receipt = dir.join(RECEIPT);
    let data = fs::read(&receipt)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .filter(|v| {
            v["to"].as_str().map(|s| s.trim_start_matches('v'))
                == Some(current.trim_start_matches('v'))
        });
    let from = data
        .as_ref()
        .and_then(|v| v["from"].as_str())
        .map(str::to_owned)
        .or(previous)
        .filter(|v| is_newer(current, v));
    let _ = fs::write(seen, current);
    if !updated && from.is_none() {
        return None;
    }
    let data = data.unwrap_or_default();
    let date = data["date"].as_str().map(str::to_owned);
    let mut body = String::new();
    for chunk in HISTORY.split("\n## v").skip(1) {
        let Some((version, notes)) = chunk.split_once('\n') else {
            continue;
        };
        let v = version.trim();
        let target = v == current.trim_start_matches('v');
        if !target && !(is_newer(current, v) && from.as_ref().is_some_and(|old| is_newer(v, old))) {
            continue;
        }
        body.push_str(&format!("## v{v}\n{}\n\n", notes.trim()));
    }
    if !body.starts_with(&format!("## {current}\n")) {
        let text = data["body"].as_str().unwrap_or_default().trim();
        let text = if text.is_empty() {
            "更新已安装。可在 GitHub 查看该版本的发布记录。"
        } else {
            text
        };
        body.insert_str(0, &format!("## {current}\n{text}\n\n"));
    }
    Some(Installed { from, date, body })
}

#[derive(Default)]
pub struct Release {
    pub version: String,
    pub groups: Vec<Group>,
}

#[derive(Default)]
pub struct Group {
    pub name: String,
    pub items: Vec<(bool, String)>,
}

impl Group {
    pub fn count(&self) -> usize {
        self.items.iter().filter(|(bullet, _)| *bullet).count()
    }
}

pub fn parse(body: &str) -> Vec<Release> {
    let mut releases = vec![Release::default()];
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("SHA256 ") {
            continue;
        }
        if let Some(v) = line
            .strip_prefix("## v")
            .filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        {
            releases.push(Release {
                version: format!("v{v}"),
                ..Default::default()
            });
            continue;
        }
        let release = releases.last_mut().unwrap();
        if line.starts_with('#') {
            let name = line.trim_start_matches('#').trim().replace("**", "");
            release.groups.push(Group {
                name,
                ..Default::default()
            });
            continue;
        }
        if release.groups.is_empty() {
            release.groups.push(Group::default());
        }
        let group = release.groups.last_mut().unwrap();
        let item = ["- ", "* ", "+ "].iter().find_map(|p| line.strip_prefix(p));
        if item.is_none() && raw.starts_with("  ") {
            if let Some((true, prev)) = group.items.last_mut() {
                prev.push(' ');
                prev.push_str(line);
                continue;
            }
        }
        group
            .items
            .push((item.is_some(), item.unwrap_or(line).to_owned()));
    }
    releases.retain(|r| !r.groups.is_empty());
    releases
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upgrade_only_once_and_only_between_versions() {
        let dir = std::env::temp_dir().join(format!(
            "ebot-notes-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(startup(&dir, "v8.0", false).is_none());
        let n = startup(&dir, "v8.0.2", true).unwrap();
        assert_eq!(n.from.as_deref(), Some("v8.0"));
        assert_eq!(parse(&n.body).len(), 2);
        assert!(startup(&dir, "v8.0.2", true).is_none());
        assert!(startup(&dir, "v8.0.1", false).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn grouped_markdown_counts_items_not_wraps_or_hashes() {
        let r = parse("说明\n### 修复\n- **标题**：正文\n  续行\n- 第二条\nSHA256 foo");
        assert_eq!(r[0].groups[1].count(), 2);
        assert!(r[0].groups[1].items[0].1.ends_with("续行"));
    }
}
