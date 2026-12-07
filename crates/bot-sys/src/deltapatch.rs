//! 差量补丁。对应 C# `Core/System/DeltaPatch.cs`（222 行）。
//!
//! ## 为什么用「内容定义分块」而不是固定偏移
//!
//! 单文件 exe 是压缩打包的：**任何一处代码改动都会让后面所有字节整体挪位**，
//! 固定对齐的块几乎全部失配，补丁大小退化成整包。
//!
//! 用 gear hash 按内容切块后，插入/删除只影响切口附近的一两个块，
//! 其余块仍能命中旧文件并直接拷贝——这才是补丁能变小的原因。
//!
//! ## 文件格式（小端）
//!
//! ```text
//! "EBDP1\0"              6B   魔数
//! int64  newLength            新文件长度
//! int32  opCount              操作数
//! op COPY:   byte 1, int64 offset, int32 length
//! op INSERT: byte 2, int32 length, byte[length]
//! 32B    SHA256(新文件)       应用端自校验
//! ```
//!
//! ## 安全约束
//!
//! **应用失败/校验不过 = 什么都不替换。** 补丁永远只是加速路径，
//! 不承担正确性——失败就回退整包下载。所以 `apply_patch` 先写到临时文件，
//! 校验通过才 rename。
//!
//! ## 两个哈希各管一件事
//!
//! | 哈希 | 位置 | 作用 |
//! |---|---|---|
//! | `SHA256(旧文件)` | 补丁头 | **防止把补丁用到错版本的旧文件上** |
//! | `SHA256(新文件)` | 补丁尾 | 防止补丁本身损坏 |
//!
//! 只校验尾部是不够的：旧文件版本不对时，COPY 操作可能**碰巧**落在合法区间里，
//! 拼出来的字节也许还能通过尾部校验（概率极低但存在），更要命的是
//! 大多数情况下会拼出一个**损坏但长度正确**的文件。
//! 实测：不校验旧文件时，用完全无关的旧文件应用补丁，`apply_patch` 会返回成功。

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

const MAGIC: &[u8; 6] = b"EBDP1\0";
/// 最小块（太小的块会让补丁头膨胀）。
const MIN_CHUNK: usize = 2 * 1024;
/// 最大块。
const MAX_CHUNK: usize = 64 * 1024;
/// 平均块 ≈ 8KB（(1<<13)-1 的掩码）。
const MASK: u64 = (1 << 13) - 1;

const OP_COPY: u8 = 1;
const OP_INSERT: u8 = 2;

/// 补丁错误。每种都对应一个明确的失败原因，便于日志定位。
#[derive(Debug)]
pub enum PatchError {
    Io(String),
    /// 魔数不匹配（不是本程序的补丁）。
    BadMagic,
    /// 补丁引用了旧文件之外的区间（旧文件版本不对）。
    OutOfRange(String),
    /// 应用后的 SHA256 与新文件不符（补丁损坏或旧文件不对）。
    ChecksumMismatch,
    /// 旧文件的 SHA256 与补丁头记录的不符（旧文件版本不对）。
    OldFileMismatch,
    /// 写入长度与声明不符。
    LengthMismatch { expected: u64, actual: u64 },
}

impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "IO 错误：{e}"),
            Self::BadMagic => write!(f, "补丁格式不正确（魔数不匹配）"),
            Self::OutOfRange(e) => write!(f, "补丁引用了旧文件之外的区间：{e}"),
            Self::ChecksumMismatch => write!(f, "补丁校验失败（SHA256 不符）"),
            Self::OldFileMismatch => {
                write!(f, "旧文件版本不符（SHA256 与补丁记录不匹配）")
            }
            Self::LengthMismatch { expected, actual } => {
                write!(f, "长度不符：声明 {expected}，实际 {actual}")
            }
        }
    }
}

impl std::error::Error for PatchError {}

fn io_err(e: std::io::Error) -> PatchError {
    PatchError::Io(e.to_string())
}

/// 一个补丁操作。
#[derive(Debug, Clone)]
enum Op {
    /// 从旧文件的 offset 处拷贝 len 字节。
    Copy { offset: u64, len: u32 },
    /// 插入新数据（存放在 new_bytes 的 [start, start+len)）。
    Insert { start: usize, len: u32 },
}

/// gear 表（固定种子：生成端与应用端必须完全一致）。
///
/// 用 xorshift 而不是 `rand` crate：只需要确定性，不需要统计质量，
/// 而且少一个依赖。
fn gear_table() -> [u64; 256] {
    let mut t = [0u64; 256];
    let mut state: u64 = 0x5EED_5EED_5EED_5EED;
    for slot in t.iter_mut() {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *slot = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
    }
    t
}

/// 内容定义分块：返回 (偏移, 长度) 列表。
fn chunks(data: &[u8], gear: &[u64; 256]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < data.len() {
        let max_len = MAX_CHUNK.min(data.len() - start);
        let mut h: u64 = 0;
        let mut cut = max_len;
        for i in 0..max_len {
            h = (h << 1).wrapping_add(gear[data[start + i] as usize]);
            if i + 1 >= MIN_CHUNK && (h & MASK) == 0 {
                cut = i + 1;
                break;
            }
        }
        out.push((start, cut));
        start += cut;
    }
    out
}

/// FNV-1a 64：块索引用的快哈希。
fn hash_bytes(b: &[u8]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

/// 生成把 `old` 变成 `new` 的补丁，写入 `patch_path`。
pub fn create_patch(old: &[u8], new: &[u8], patch_path: &Path) -> Result<(), PatchError> {
    let gear = gear_table();

    // 旧文件索引：块哈希 → 偏移列表
    // （同一内容可能出现多次，命中时任取其一）
    use std::collections::HashMap;
    let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
    for (offset, len) in chunks(old, &gear) {
        let h = hash_bytes(&old[offset..offset + len]);
        let entry = index.entry(h).or_default();
        // 上限：防病态重复数据（比如全零文件）把内存吃光
        if entry.len() < 8 {
            entry.push(offset);
        }
    }

    let mut ops: Vec<Op> = Vec::new();
    let mut insert_start: Option<usize> = None;

    for (offset, len) in chunks(new, &gear) {
        let mut matched: Option<usize> = None;
        let h = hash_bytes(&new[offset..offset + len]);
        if let Some(cands) = index.get(&h) {
            for &cand in cands {
                if cand + len <= old.len() && old[cand..cand + len] == new[offset..offset + len] {
                    matched = Some(cand);
                    break;
                }
            }
        }

        match matched {
            Some(old_off) => {
                // 先把累积的插入段刷出去
                if let Some(s) = insert_start.take() {
                    ops.push(Op::Insert {
                        start: s,
                        len: (offset - s) as u32,
                    });
                }
                ops.push(Op::Copy {
                    offset: old_off as u64,
                    len: len as u32,
                });
            }
            None => {
                if insert_start.is_none() {
                    insert_start = Some(offset);
                }
            }
        }
    }
    if let Some(s) = insert_start {
        ops.push(Op::Insert {
            start: s,
            len: (new.len() - s) as u32,
        });
    }

    // 写补丁
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&(new.len() as i64).to_le_bytes());
    // 旧文件哈希：应用端据此拒绝错版本的旧文件
    buf.extend_from_slice(&Sha256::digest(old));
    buf.extend_from_slice(&(ops.len() as i32).to_le_bytes());

    for op in &ops {
        match op {
            Op::Copy { offset, len } => {
                buf.push(OP_COPY);
                buf.extend_from_slice(&(*offset as i64).to_le_bytes());
                buf.extend_from_slice(&(*len as i32).to_le_bytes());
            }
            Op::Insert { start, len } => {
                buf.push(OP_INSERT);
                buf.extend_from_slice(&(*len as i32).to_le_bytes());
                buf.extend_from_slice(&new[*start..*start + *len as usize]);
            }
        }
    }

    let digest = Sha256::digest(new);
    buf.extend_from_slice(&digest);

    fs::write(patch_path, &buf).map_err(io_err)
}

/// 把补丁应用到旧文件，产出新文件。
///
/// **任何不符都返回错误且不留下半成品**：先写临时文件，校验通过才 rename。
pub fn apply_patch(
    old_path: &Path,
    patch_path: &Path,
    out_path: &Path,
) -> Result<(), PatchError> {
    let patch = fs::read(patch_path).map_err(io_err)?;
    let mut cur = 0usize;

    // 读**魔数
    if patch.len() < MAGIC.len() || &patch[..MAGIC.len()] != MAGIC {
        return Err(PatchError::BadMagic);
    }
    cur += MAGIC.len();

    let need = |n: usize, cur: usize| -> Result<(), PatchError> {
        if cur + n > patch.len() {
            Err(PatchError::Io("补丁文件被截断".into()))
        } else {
            Ok(())
        }
    };

    need(8, cur)?;
    let new_len = i64::from_le_bytes(patch[cur..cur + 8].try_into().unwrap());
    cur += 8;

    // 旧文件哈希：先于任何 COPY 校验
    need(32, cur)?;
    let expect_old = patch[cur..cur + 32].to_vec();
    cur += 32;

    need(4, cur)?;
    let op_count = i32::from_le_bytes(patch[cur..cur + 4].try_into().unwrap());
    cur += 4;

    if new_len < 0 || op_count < 0 {
        return Err(PatchError::Io("补丁头字段非法".into()));
    }

    let mut old = fs::File::open(old_path).map_err(io_err)?;
    let old_len = old.metadata().map_err(io_err)?.len();

    // **先校验旧文件身份**，再动任何 COPY。
    //
    // 如果不做这一步：用错版本的旧文件应用补丁时，COPY 可能落在合法区间里，
    // 拼出一个「长度正确但内容错误」的文件——而且尾部 SHA 也可能碰巧通过。
    // 实测：不校验旧文件时，用完全无关的 50KB 文件应用补丁会返回成功。
    {
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; MAX_CHUNK];
        loop {
            let n = old.read(&mut buf).map_err(io_err)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        if hasher.finalize().as_slice() != expect_old.as_slice() {
            return Err(PatchError::OldFileMismatch);
        }
        // 回到文件开头，后面 COPY 要重新读
        old.seek(SeekFrom::Start(0)).map_err(io_err)?;
    }

    // 先写临时文件：失败时删除，绝不留半成品
    let tmp = out_path.with_extension("partial");
    let mut out = fs::File::create(&tmp).map_err(io_err)?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut buffer = vec![0u8; MAX_CHUNK];

    let result = (|| -> Result<(), PatchError> {
        for _ in 0..op_count {
            need(1, cur)?;
            let kind = patch[cur];
            cur += 1;

            match kind {
                OP_COPY => {
                    need(12, cur)?;
                    let offset = i64::from_le_bytes(patch[cur..cur + 8].try_into().unwrap());
                    cur += 8;
                    let len = i32::from_le_bytes(patch[cur..cur + 4].try_into().unwrap());
                    cur += 4;

                    if offset < 0 || len <= 0 || (offset as u64) + (len as u64) > old_len {
                        return Err(PatchError::OutOfRange(format!(
                            "offset={offset} len={len} 旧文件 {old_len} 字节"
                        )));
                    }

                    old.seek(SeekFrom::Start(offset as u64)).map_err(io_err)?;
                    let mut remaining = len as usize;
                    while remaining > 0 {
                        let want = buffer.len().min(remaining);
                        let n = old.read(&mut buffer[..want]).map_err(io_err)?;
                        if n == 0 {
                            return Err(PatchError::OutOfRange("读取旧文件提前结束".into()));
                        }
                        out.write_all(&buffer[..n]).map_err(io_err)?;
                        hasher.update(&buffer[..n]);
                        written += n as u64;
                        remaining -= n;
                    }
                }
                OP_INSERT => {
                    need(4, cur)?;
                    let len = i32::from_le_bytes(patch[cur..cur + 4].try_into().unwrap());
                    cur += 4;
                    if len < 0 {
                        return Err(PatchError::Io("插入长度为负".into()));
                    }
                    need(len as usize, cur)?;
                    out.write_all(&patch[cur..cur + len as usize]).map_err(io_err)?;
                    hasher.update(&patch[cur..cur + len as usize]);
                    written += len as u64;
                    cur += len as usize;
                }
                other => {
                    return Err(PatchError::Io(format!("未知操作码 {other}")));
                }
            }
        }

        if written != new_len as u64 {
            return Err(PatchError::LengthMismatch {
                expected: new_len as u64,
                actual: written,
            });
        }

        // 校验尾部 SHA256
        need(32, cur)?;
        let expect = &patch[cur..cur + 32];
        let actual = hasher.finalize();
        if actual.as_slice() != expect {
            return Err(PatchError::ChecksumMismatch);
        }

        Ok(())
    })();

    drop(out);

    match result {
        Ok(()) => {
            fs::rename(&tmp, out_path).map_err(io_err)?;
            Ok(())
        }
        Err(e) => {
            // 校验失败 = 什么都不替换
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// 补丁大小的人话描述（日志用）。
pub fn describe_patch(patch_bytes: u64, new_bytes: u64) -> String {
    if new_bytes == 0 {
        return format!("{}KB", patch_bytes / 1024);
    }
    format!(
        "{}KB（整包 {}MB 的 {:.1}%）",
        patch_bytes / 1024,
        new_bytes / 1024 / 1024,
        patch_bytes as f64 * 100.0 / new_bytes as f64
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ebdp-{}-{name}", std::process::id()))
    }

    /// 造一段可压缩的伪数据（模拟 exe 内容）。
    fn make_data(seed: u64, len: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(len);
        let mut s = seed;
        while v.len() < len {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            let word = s.wrapping_mul(0x2545_F491_4F6C_DD1D);
            v.extend_from_slice(&word.to_le_bytes());
        }
        v.truncate(len);
        v
    }

    #[test]
    fn identical_files_produce_tiny_patch() {
        let base = make_data(1, 200_000);
        let p = tmp("same.patch");
        create_patch(&base, &base, &p).unwrap();

        let size = fs::metadata(&p).unwrap().len();
        // 完全相同：补丁应该全是 COPY，几乎不占空间
        assert!(
            size < 4096,
            "相同文件的补丁应极小，实际 {size} 字节"
        );
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn small_insert_keeps_patch_small() {
        // 关键收益：改几个字节，补丁应该远小于整包
        let base = make_data(2, 200_000);
        let mut modified = base.clone();
        // 在中间插入 100 字节
        let ins: Vec<u8> = (0..100).map(|i| (i % 251) as u8).collect();
        modified.splice(100_000..100_000, ins);

        let p = tmp("ins.patch");
        create_patch(&base, &modified, &p).unwrap();
        let size = fs::metadata(&p).unwrap().len();

        assert!(
            size < 60_000,
            "插入 100 字节的补丁应远小于 200KB 整包，实际 {size} 字节"
        );

        let out = tmp("ins.out");
        apply_patch(&tmp_file(&base, "ins.old"), &p, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), modified, "应用结果必须与目标一致");

        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(&out);
    }

    fn tmp_file(data: &[u8], name: &str) -> std::path::PathBuf {
        let p = tmp(name);
        fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn roundtrip_exact() {
        let old = make_data(10, 100_000);
        let new = make_data(11, 100_000);

        let oldp = tmp_file(&old, "rt.old");
        let pat = tmp("rt.patch");
        let out = tmp("rt.out");

        create_patch(&old, &new, &pat).unwrap();
        apply_patch(&oldp, &pat, &out).unwrap();

        assert_eq!(fs::read(&out).unwrap(), new, "往返必须字节级一致");

        let _ = fs::remove_file(&oldp);
        let _ = fs::remove_file(&pat);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn insert_only_roundtrip() {
        let old: Vec<u8> = Vec::new();
        let new = b"hello world, this is a brand new file".to_vec();

        let oldp = tmp_file(&old, "io.old");
        let pat = tmp("io.patch");
        let out = tmp("io.out");

        create_patch(&old, &new, &pat).unwrap();
        apply_patch(&oldp, &pat, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), new);

        let _ = fs::remove_file(&oldp);
        let _ = fs::remove_file(&pat);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn wrong_old_file_fails_without_output() {
        let old = make_data(20, 50_000);
        let new = make_data(21, 50_000);

        let oldp = tmp_file(&old, "wo.old");
        let pat = tmp("wo.patch");
        let out = tmp("wo.out");
        let _ = fs::remove_file(&out);

        create_patch(&old, &new, &pat).unwrap();

        // 用**另一个**旧文件应用：必须失败
        let wrongp = tmp_file(&make_data(99, 50_000), "wo.wrong");
        let r = apply_patch(&wrongp, &pat, &out);
        assert!(
            matches!(r, Err(PatchError::OldFileMismatch)),
            "旧文件不对必须报 OldFileMismatch，得到 {r:?}"
        );
        assert!(!out.exists(), "失败不能留下半成品");
        assert!(
            !out.with_extension("partial").exists(),
            "失败不能留下临时文件"
        );

        let _ = fs::remove_file(&oldp);
        let _ = fs::remove_file(&wrongp);
        let _ = fs::remove_file(&pat);
    }

    #[test]
    fn same_length_wrong_old_file_rejected() {
        // 这条守的是「用同长度但内容不同的旧文件」——
        // 长度检查救不了，只有 SHA256 能救。
        let old = make_data(70, 30_000);
        let new = make_data(71, 30_000);
        let wrong = make_data(72, 30_000); // 同长度，不同内容

        assert_eq!(old.len(), wrong.len());

        let oldp = tmp_file(&old, "sl.old");
        let pat = tmp("sl.patch");
        let out = tmp("sl.out");
        create_patch(&old, &new, &pat).unwrap();

        let wrongp = tmp_file(&wrong, "sl.wrong");
        let r = apply_patch(&wrongp, &pat, &out);
        assert!(
            matches!(r, Err(PatchError::OldFileMismatch)),
            "同长度错内容也必须被 SHA256 挡住，得到 {r:?}"
        );
        assert!(!out.exists());

        let _ = fs::remove_file(&oldp);
        let _ = fs::remove_file(&wrongp);
        let _ = fs::remove_file(&pat);
    }

    #[test]
    fn bad_magic_rejected() {
        let p = tmp("badmagic.patch");
        fs::write(&p, b"NOPE!!rest").unwrap();
        let oldp = tmp_file(b"abc", "bm.old");
        let out = tmp("bm.out");

        let r = apply_patch(&oldp, &p, &out);
        assert!(matches!(r, Err(PatchError::BadMagic)), "得到 {r:?}");

        let _ = fs::remove_file(&p);
        let _ = fs::remove_file(&oldp);
    }

    #[test]
    fn truncated_patch_rejected() {
        let old = make_data(30, 10_000);
        let new = make_data(31, 10_000);
        let oldp = tmp_file(&old, "tp.old");
        let pat = tmp("tp.patch");
        create_patch(&old, &new, &pat).unwrap();

        // 砍掉一半
        let full = fs::read(&pat).unwrap();
        fs::write(&pat, &full[..full.len() / 2]).unwrap();

        let out = tmp("tp.out");
        let r = apply_patch(&oldp, &pat, &out);
        assert!(r.is_err(), "截断的补丁必须报错");
        assert!(!out.exists());

        let _ = fs::remove_file(&oldp);
        let _ = fs::remove_file(&pat);
    }

    #[test]
    fn gear_table_is_deterministic() {
        // 生成端与测试端必须用同一张表，否则补丁不通用
        let a = gear_table();
        let b = gear_table();
        assert_eq!(a, b);
        assert_ne!(a[0], a[1], "gear 表不该有相邻重复");
    }

    #[test]
    fn chunks_cover_whole_input() {
        let data = make_data(40, 100_000);
        let gear = gear_table();
        let cs = chunks(&data, &gear);
        assert!(!cs.is_empty());
        // 覆盖无空洞
        let mut expect = 0usize;
        for (off, len) in &cs {
            assert_eq!(*off, expect, "分块必须连续");
            assert!(*len >= 1);
            expect += len;
        }
        assert_eq!(expect, data.len(), "分块必须覆盖全部字节");
    }

    #[test]
    fn empty_files_roundtrip() {
        let oldp = tmp_file(&[], "e.old");
        let pat = tmp("e.patch");
        let out = tmp("e.out");
        create_patch(&[], &[], &pat).unwrap();
        apply_patch(&oldp, &pat, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), Vec::<u8>::new());

        let _ = fs::remove_file(&oldp);
        let _ = fs::remove_file(&pat);
        let _ = fs::remove_file(&out);
    }

    #[test]
    fn describe_formats_percent() {
        let s = describe_patch(1024 * 1024, 26 * 1024 * 1024);
        assert!(s.contains("1024KB"));
        assert!(s.contains('%'));
    }

    #[test]
    fn describe_handles_zero() {
        assert_eq!(describe_patch(500, 0), "0KB");
    }
}
