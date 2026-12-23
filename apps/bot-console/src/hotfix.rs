//! 单个签名快照包含两个区服。只更新托管缓存，后台绝不改正在使用的 OCR 规则。
use bot_vision::lexicon::{self, LexiconOverrides};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io::Write, path::Path};

const FILE: &str = "lexicon.signed.json";
const LIMIT: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    revision: u64,
    regions: BTreeMap<String, serde_json::Value>,
    retired_list: Vec<String>,
}

struct Verified {
    revision: u64,
    rules: BTreeMap<String, LexiconOverrides>,
}

fn parse(payload: &str) -> Result<Verified, String> {
    let data: Snapshot = serde_json::from_str(payload).map_err(|e| e.to_string())?;
    let mut rules = BTreeMap::new();
    if data.revision == 0 || data.regions.len() + data.retired_list.len() != 2 {
        return Err("需要有效修订号和完整的两区词表或停用声明".into());
    }
    for region in ["cn", "intl"] {
        let retired = data.retired_list.iter().any(|id| id == region);
        match (retired, data.regions.get(region)) {
            (true, None) => (),
            (false, Some(value))
                if value["version"] == 1 && value["phrase_aliases"].is_object() =>
            {
                rules.insert(
                    region.to_owned(),
                    lexicon::parse_managed(&value.to_string())?,
                );
            }
            _ => return Err(format!("{region} 词表格式或停用状态错误")),
        }
    }
    Ok(Verified {
        revision: data.revision,
        rules,
    })
}

fn verify(raw: &str) -> Result<Verified, String> {
    if raw.len() > LIMIT {
        return Err("词表超过 256 KiB".into());
    }
    parse(&bot_sys::signed::open("lexicon", raw)?)
}

fn cached(dir: &Path) -> Option<(Verified, String)> {
    [FILE, "previous.json"]
        .into_iter()
        .filter_map(|name| {
            let path = dir.join(name);
            if fs::metadata(&path).ok()?.len() > LIMIT as u64 {
                return None;
            }
            let raw = fs::read_to_string(path).ok()?;
            Some((verify(&raw).ok()?, raw))
        })
        .max_by_key(|(item, _)| item.revision)
}

fn commit(dir: &Path, name: &str, raw: &str) -> Result<(), String> {
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
    let result = file.write_all(raw.as_bytes()).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.map_err(|e| e.to_string())
}

fn install(dir: &Path, raw: &str) -> Result<String, String> {
    let next = verify(raw)?;
    let rev = next.revision;
    if let Some((old, bytes)) = cached(dir) {
        if rev == old.revision && bytes == raw {
            return Ok(format!("词表 r{rev} 已是最新"));
        }
        if rev <= old.revision {
            return Err("词表修订号回退或重复，保留已验证版本".into());
        }
        commit(dir, "previous.json", &bytes)?;
    }
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    commit(dir, FILE, raw)?;
    Ok(format!("词表 r{rev} 已验签，下次挂机生效"))
}

pub fn refresh(data_dir: &Path, base: &str) -> Result<String, String> {
    let url = format!("{}/{FILE}", base.trim_end_matches('/'));
    let response =
        bot_sys::http::get(&url, "Cache-Control: no-cache\r\n").map_err(|e| e.to_string())?;
    match response.status {
        404 => Ok("暂无已发布的词表".into()),
        200 => install(&data_dir.join("hotfix"), &response.body),
        status => Err(format!("HTTP {status}")),
    }
}

pub fn activate(data_dir: &Path, region: &str) -> Result<String, String> {
    for name in [
        format!("lexicon-overrides-{region}.json"),
        "lexicon-overrides.json".into(),
    ] {
        let path = data_dir.join(&name);
        if path.is_file() {
            let count = lexicon::reload_from_file(&path)?;
            return Ok(format!("本地词表优先，{name} 共 {count} 条"));
        }
    }
    if let Some((mut item, _)) = cached(&data_dir.join("hotfix")) {
        if let Some(rules) = item.rules.remove(region) {
            let count = rules.phrase_aliases.len();
            lexicon::activate_managed(rules);
            return Ok(format!(
                "已启用 {region} 签名词表 r{}，共 {count} 条",
                item.revision
            ));
        }
    }
    lexicon::reset_to_default();
    Ok("使用内置纠错词表".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 本机签名链联调。CI 不把发布私钥交给测试二进制。
    #[test]
    fn signed_cache_round_trip() {
        let Some(input) = std::env::var_os("EBOT_SIGNED_TEST_DIR") else {
            return;
        };
        let input = Path::new(&input);
        let data = std::env::temp_dir().join(format!("lexicon-test-{}", std::process::id()));
        let dir = data.join("hotfix");
        let first = fs::read_to_string(input.join("one.json")).unwrap();
        let second = fs::read_to_string(input.join("two.json")).unwrap();
        let local = data.join("lexicon-overrides-cn.json");
        fs::create_dir_all(&data).unwrap();
        fs::write(&local, "{}").unwrap();
        install(&dir, &first).unwrap();
        install(&dir, &second).unwrap();
        assert!(install(&dir, &first).is_err());
        let mut tampered: serde_json::Value = serde_json::from_str(&second).unwrap();
        tampered["payload"] = "{}".into();
        assert!(install(&dir, &tampered.to_string()).is_err());
        assert_eq!(cached(&dir).unwrap().1, second);
        fs::write(dir.join(FILE), "damaged").unwrap();
        assert_eq!(cached(&dir).unwrap().1, first);
        assert_eq!(fs::read_to_string(local).unwrap(), "{}");
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn require_each_region_exactly_once_and_validate_all_before_install() {
        let mut data = serde_json::json!({"revision":2, "regions":{"cn":{"version":1, "phrase_aliases":{"a":"b"}}}, "retired_list":["intl"]});
        let item = parse(&data.to_string()).unwrap();
        assert_eq!(item.rules.len(), 1);
        assert_eq!(item.rules["cn"].phrase_aliases["a"], "b");
        for bad in ["cn", "../intl"] {
            data["retired_list"][0] = bad.into();
            assert!(parse(&data.to_string()).is_err());
        }
        data["retired_list"] = serde_json::json!([]);
        data["regions"]["intl"] = serde_json::json!({"version":1,"phrase_aliases":{"x":""}});
        assert!(parse(&data.to_string()).is_err());
        assert!(verify(&data.to_string()).is_err());
    }
}
