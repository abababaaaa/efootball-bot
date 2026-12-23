//! Ed25519 校验入口。签名绑定产品、协议、用途和载荷摘要，下载端不能提供公钥。
use ring::signature::{UnparsedPublicKey, ED25519};
use sha2::{Digest, Sha256};

const PUBLIC: &str = include_str!("../../../tools/update-public.hex");

fn decode<const N: usize>(text: &str) -> Result<[u8; N], String> {
    if text.len() != 2 * N || !text.is_ascii() {
        return Err("更新签名长度错误".into());
    }
    let mut bytes = [0; N];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| "更新签名格式错误")?;
    }
    Ok(bytes)
}

pub fn open(kind: &str, envelope: &str) -> Result<String, String> {
    verify(&decode::<32>(PUBLIC.trim())?, kind, envelope)
}

fn verify(key: &[u8], kind: &str, envelope: &str) -> Result<String, String> {
    let doc: serde_json::Value = serde_json::from_str(envelope).map_err(|_| "更新信封格式错误")?;
    let digest = doc["sha256"].as_str().ok_or("缺少摘要")?;
    let sig = decode::<64>(doc["signature"].as_str().ok_or("缺少签名")?)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(format!("Ebot-r/v1/{kind}\n{digest}").as_bytes(), &sig)
        .map_err(|_| "更新签名不可信")?;
    let payload = doc["payload"].as_str().ok_or("缺少更新内容")?;
    if format!("{:x}", Sha256::digest(payload.as_bytes())) != digest {
        return Err("更新内容 SHA256 不符".into());
    }
    Ok(payload.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn binds_content_key_and_channel() {
        let key = Ed25519KeyPair::from_seed_unchecked(&[3; 32]).unwrap();
        let digest = format!("{:x}", Sha256::digest(b"{}"));
        let sig = key.sign(format!("Ebot-r/v1/app\n{digest}").as_bytes());
        let signature: String = sig.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let mut doc = serde_json::json!({"sha256":digest,"signature":signature,"payload":"{}"});
        let public = key.public_key().as_ref();
        assert_eq!(verify(public, "app", &doc.to_string()).unwrap(), "{}");
        assert!(verify(public, "lexicon", &doc.to_string()).is_err());
        assert!(open("app", &doc.to_string()).is_err());
        doc["payload"] = "[]".into();
        assert!(verify(public, "app", &doc.to_string()).is_err());
        assert!(open("app", "{}").is_err());
    }
}
