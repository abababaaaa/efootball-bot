//! 单文件更新格式，整数均为小端。
//! 公共结构：6 字节魔数、目标长度 u64、旧文件 SHA256、u32 字段、载荷、新文件 SHA256。
//! EBDP1 的 u32 为 COPY / INSERT 操作数，保留供旧客户端升级。
//! EBDP2 的 u32 为 zlib 载荷字节数。解压后重复出现 (旧偏移 u32, 长度 u32, 差值字节串)。
//! 先验旧文件、再分段合成到临时文件，长度和摘要都正确后才替换输出。

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

const MAGIC: &[u8; 6] = b"EBDP1\0";
const MAGIC_V2: &[u8; 6] = b"EBDP2\0";
const MAX_IMAGE: usize = 512 * 1024 * 1024;
const MAX_CHUNK: usize = 64 * 1024;
const SAMPLE: usize = 16;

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
    LengthMismatch {
        expected: u64,
        actual: u64,
    },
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

/// 仅在制作补丁时建索引。每 8 字节取一个 16 字节样本，索引最大 32 MiB。
/// 同一位置的大部分字节仍相等时保留对齐，跳过链接器改写的短地址。
fn align(
    old: &[u8],
    new: &[u8],
    mut emit: impl FnMut(usize, usize, usize) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // 在 80 字节内有至少 59 字节相同时跳过短改动。换位置要多匹配
    // 12 字节以上，抵消区段头的成本和重复指令带来的抖动。
    const WINDOW: usize = 80;
    let slots = (old.len() / 8).clamp(2, 1 << 23).next_power_of_two();
    let shift = 32 - slots.trailing_zeros();
    let index = |s: &[u8]| -> usize {
        let word = |i| u32::from_le_bytes(s[i..i + 4].try_into().unwrap());
        let h = word(0) ^ word(12).wrapping_mul(0x238ba12b) ^ word(7);
        (h.wrapping_mul(0x9e3779b1) >> shift) as usize
    };
    let mut table = vec![u32::MAX; slots];
    for (i, sample) in old.windows(SAMPLE).enumerate().step_by(8) {
        table[index(sample)] = i as u32;
    }
    let (mut start, mut base, mut pos) = (0, 0, 0);
    while pos + SAMPLE <= new.len() {
        let current = base + (pos - start);
        if old.get(current) == Some(&new[pos]) {
            pos += 1;
            continue;
        }
        let target = &new[pos..(pos + WINDOW).min(new.len())];
        let score = |offset| -> usize {
            old.get(offset..)
                .unwrap_or_default()
                .iter()
                .zip(target)
                .filter(|(a, b)| a == b)
                .count()
        };
        let keep = score(current);
        if keep > 58 {
            pos += 24;
            continue;
        }
        let hit = table[index(target)] as usize;
        if hit == u32::MAX as usize
            || old[hit..hit + SAMPLE] != target[..SAMPLE]
            || score(hit) <= keep + 12
        {
            pos += 1;
            continue;
        }
        // 索引只采样了部分起点，向左补齐匹配前缀。
        let mut back = 0;
        while back < pos - start && back < hit && old[hit - back - 1] == new[pos - back - 1] {
            back += 1;
        }
        if start < pos - back {
            emit(start, base, pos - back - start)?;
        }
        start = pos - back;
        base = hit - back;
        pos += SAMPLE;
    }
    if start < new.len() {
        emit(start, base, new.len() - start)?;
    }
    Ok(())
}

/// EBDP2 中一个区段记录旧文件起点、长度和逐字节差值，超出旧文件部分按原文保存。
/// 调用方限定文件大小，区段长度和偏移都能装入 u32。
pub fn create_patch(old: &[u8], new: &[u8], patch_path: &Path) -> Result<(), PatchError> {
    check_sizes(old, new)?;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    let mut scratch = vec![0; MAX_CHUNK];
    align(old, new, |start, base, len| {
        encoder.write_all(&(base as u32).to_le_bytes())?;
        encoder.write_all(&(len as u32).to_le_bytes())?;
        let mut src = base;
        for part in new[start..start + len].chunks(MAX_CHUNK) {
            for (i, &byte) in part.iter().enumerate() {
                scratch[i] = byte.wrapping_sub(old.get(src + i).copied().unwrap_or(0));
            }
            encoder.write_all(&scratch[..part.len()])?;
            src += part.len();
        }
        Ok(())
    })
    .map_err(io_err)?;
    let payload = encoder.finish().map_err(io_err)?;
    let mut out = fs::File::create(patch_path).map_err(io_err)?;
    for part in [
        MAGIC_V2.as_slice(),
        &(new.len() as u64).to_le_bytes(),
        &Sha256::digest(old),
        &(payload.len() as u32).to_le_bytes(),
        &payload,
        &Sha256::digest(new),
    ] {
        out.write_all(part).map_err(io_err)?;
    }
    Ok(())
}

fn check_sizes(old: &[u8], new: &[u8]) -> Result<(), PatchError> {
    if old.len().max(new.len()) > MAX_IMAGE {
        return Err(PatchError::OutOfRange("文件过大，使用整包更新".into()));
    }
    Ok(())
}

/// 旧客户端只能读 COPY / INSERT。仍按新算法定位，在对齐的区段内复用连续相同字节。
pub fn create_legacy_patch(old: &[u8], new: &[u8], patch_path: &Path) -> Result<(), PatchError> {
    check_sizes(old, new)?;
    let mut ops = Vec::new();
    let mut pending = 0;
    align(old, new, |start, base, len| {
        let limit = len.min(old.len().saturating_sub(base));
        let mut i = 0;
        while i < limit {
            if old[base + i] != new[start + i] {
                i += 1;
                continue;
            }
            let first = i;
            while i < limit && old[base + i] == new[start + i] {
                i += 1;
            }
            // COPY 头 13 字节，切开一段 INSERT 另需 5 字节。
            if i - first > 18 {
                if start + first > pending {
                    ops.push(Op::Insert {
                        start: pending,
                        len: (start + first - pending) as u32,
                    });
                }
                ops.push(Op::Copy {
                    offset: (base + first) as u64,
                    len: (i - first) as u32,
                });
                pending = start + i;
            }
        }
        Ok(())
    })
    .map_err(io_err)?;
    if pending < new.len() {
        ops.push(Op::Insert {
            start: pending,
            len: (new.len() - pending) as u32,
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

/// 从受限的压缩区读取。每段至少产生 1 字节，所有读取和写入都受目标长度约束。
fn apply_residual(
    payload: &[u8],
    old: &mut fs::File,
    old_len: u64,
    out: &mut fs::File,
    new_len: u64,
    hash: &mut Sha256,
) -> Result<(), PatchError> {
    let mut decoder = flate2::bufread::ZlibDecoder::new(payload);
    let mut remaining = new_len;
    // 每次切换锚点至少前进一个样本，另有一个起始段。拒绝大量单字节段。
    let mut segments = new_len / SAMPLE as u64 + 1;
    let mut base = vec![0; MAX_CHUNK];
    let mut buf = vec![0; MAX_CHUNK];
    while remaining > 0 {
        if segments == 0 {
            return Err(PatchError::OutOfRange("差值区段过多".into()));
        }
        segments -= 1;
        let mut header = [0u8; 8];
        decoder.read_exact(&mut header).map_err(io_err)?;
        let src = u32::from_le_bytes(header[..4].try_into().unwrap()) as u64;
        let mut len = u32::from_le_bytes(header[4..].try_into().unwrap()) as u64;
        if src > old_len || len == 0 || len > remaining {
            return Err(PatchError::OutOfRange("差值区段越界".into()));
        }
        remaining -= len;
        let mut available = old_len - src;
        old.seek(SeekFrom::Start(src)).map_err(io_err)?;
        while len != 0 {
            let take = len.min(MAX_CHUNK as u64) as usize;
            decoder.read_exact(&mut buf[..take]).map_err(io_err)?;
            let n = available.min(take as u64) as usize;
            old.read_exact(&mut base[..n]).map_err(io_err)?;
            for i in 0..n {
                buf[i] = buf[i].wrapping_add(base[i]);
            }
            out.write_all(&buf[..take]).map_err(io_err)?;
            hash.update(&buf[..take]);
            available -= n as u64;
            len -= take as u64;
        }
    }
    if decoder.read(&mut [0]).map_err(io_err)? != 0 || decoder.total_in() != payload.len() as u64 {
        return Err(PatchError::Io("差值数据尾部异常".into()));
    }
    Ok(())
}

/// 把补丁应用到旧文件，产出新文件。
///
/// **任何不符都返回错误且不留下半成品**：先写临时文件，校验通过才 rename。
pub fn apply_patch(old_path: &Path, patch_path: &Path, out_path: &Path) -> Result<(), PatchError> {
    let mut patch = Vec::new();
    // 压缩补丁偶尔会比原文大。即使手动回放损坏的文件也限制读取量。
    let limit = (MAX_IMAGE * 2) as u64;
    fs::File::open(patch_path)
        .map_err(io_err)?
        .take(limit + 1)
        .read_to_end(&mut patch)
        .map_err(io_err)?;
    if patch.len() as u64 > limit {
        return Err(PatchError::OutOfRange("补丁文件过大".into()));
    }
    let mut cur = 0usize;

    // 读取魔数
    let residual = patch.starts_with(MAGIC_V2);
    if !residual && !patch.starts_with(MAGIC) {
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

    if new_len < 0 || new_len > MAX_IMAGE as i64 || op_count < 0 {
        return Err(PatchError::Io("补丁头字段非法".into()));
    }

    if residual && patch.len() != cur + op_count as usize + 32 {
        return Err(PatchError::Io("压缩载荷长度不符".into()));
    }

    let mut old = fs::File::open(old_path).map_err(io_err)?;
    let old_len = old.metadata().map_err(io_err)?.len();

    // 在创建临时输出前拒绝与补丁不匹配的旧文件。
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

    let result = (|| -> Result<(), PatchError> {
        if residual {
            let end = cur + op_count as usize;
            apply_residual(
                &patch[cur..end],
                &mut old,
                old_len,
                &mut out,
                new_len as u64,
                &mut hasher,
            )?;
            cur = end;
            written = new_len as u64;
        } else {
            let mut buffer = vec![0u8; MAX_CHUNK];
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

                        if written + len as u64 > new_len as u64 {
                            return Err(PatchError::OutOfRange("COPY 超出目标长度".into()));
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
                        if len < 0 || written + len as u64 > new_len as u64 {
                            return Err(PatchError::OutOfRange("INSERT 长度非法".into()));
                        }
                        need(len as usize, cur)?;
                        out.write_all(&patch[cur..cur + len as usize])
                            .map_err(io_err)?;
                        hasher.update(&patch[cur..cur + len as usize]);
                        written += len as u64;
                        cur += len as usize;
                    }
                    other => {
                        return Err(PatchError::Io(format!("未知操作码 {other}")));
                    }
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
        if cur + 32 != patch.len() {
            return Err(PatchError::Io("补丁含多余数据".into()));
        }
        let expect = &patch[cur..cur + 32];
        let actual = hasher.finalize();
        if actual.as_slice() != expect {
            return Err(PatchError::ChecksumMismatch);
        }

        Ok(())
    })();

    drop(out);

    let result = result.and_then(|()| fs::rename(&tmp, out_path).map_err(io_err));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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
        assert!(size < 4096, "相同文件的补丁应极小，实际 {size} 字节");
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
    fn shifted_code_with_frequent_address_changes() {
        let old = make_data(48, 2_000_000);
        let mut new = old.clone();
        for block in new.chunks_exact_mut(48) {
            block[12] = block[12].wrapping_add(17);
            block[13] = block[13].wrapping_sub(3);
        }
        new.splice(133_000..133_000, b"inserted text".iter().copied());
        let oldp = tmp_file(&old, "shift.old");
        let p = tmp("shift.patch");
        let out = tmp("shift.out");
        create_legacy_patch(&old, &new, &p).unwrap();
        let v1_size = fs::metadata(&p).unwrap().len();
        assert!(fs::read(&p).unwrap().starts_with(MAGIC));
        apply_patch(&oldp, &p, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), new);
        create_patch(&old, &new, &p).unwrap();
        assert!(fs::read(&p).unwrap().starts_with(MAGIC_V2));
        assert!(fs::metadata(&p).unwrap().len() < v1_size / 8);
        apply_patch(&oldp, &p, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), new);
        for path in [oldp, p, out] {
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn damaged_residual_never_replaces_the_output() {
        let p = tmp("damaged.patch");
        let old = tmp_file(b"original", "damaged.old");
        let out = tmp_file(b"keep", "damaged.out");
        create_patch(b"original", b"updated", &p).unwrap();
        let original = fs::read(&p).unwrap();
        for index in [6, 14, 46, 50, original.len() - 33, original.len() - 1] {
            let mut patch = original.clone();
            patch[index] ^= 1;
            fs::write(&p, patch).unwrap();
            assert!(apply_patch(&old, &p, &out).is_err(), "{index}");
            assert_eq!(fs::read(&out).unwrap(), b"keep");
            assert!(!out.with_extension("partial").exists());
        }
        for path in [old, p, out] {
            let _ = fs::remove_file(path);
        }
    }

    #[test]
    fn reject_overlong_or_empty_segments_before_writing() {
        let old = tmp_file(b"abc", "limits.old");
        let out = tmp_file(b"preserve", "limits.out");
        let p = tmp("limits.patch");
        create_patch(b"abc", b"abc", &p).unwrap();
        let valid = fs::read(&p).unwrap();
        for (src, len) in [(4u32, 3u32), (0, 4), (0, 0), (0, 1)] {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
            encoder.write_all(&src.to_le_bytes()).unwrap();
            encoder.write_all(&len.to_le_bytes()).unwrap();
            encoder.write_all(&[0; 3]).unwrap();
            let bad = encoder.finish().unwrap();
            let mut patch = valid[..46].to_vec();
            patch.extend_from_slice(&(bad.len() as u32).to_le_bytes());
            patch.extend(bad);
            patch.extend_from_slice(&valid[valid.len() - 32..]);
            fs::write(&p, patch).unwrap();
            assert!(matches!(
                apply_patch(&old, &p, &out),
                Err(PatchError::OutOfRange(_))
            ));
            assert_eq!(fs::read(&out).unwrap(), b"preserve");
            assert!(!out.with_extension("partial").exists());
        }
        for path in [old, p, out] {
            let _ = fs::remove_file(path);
        }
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
