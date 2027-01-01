//! 反馈包 ZIP 写入器。优先压缩文本，已压缩图片和无收益的条目原样存储。
//! 支持：文件名 UTF-8（通用标志位 bit 11）、单个文件 < 4 GB、条目数 < 65535。

use std::io::{self, Write};

/// CRC-32（IEEE 802.3，多项式 0xEDB88320），ZIP 与 PNG 用的都是这个。
fn crc32_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    })
}

/// 算一段字节的 CRC32。`crc` 传 0 起算，增量可续传。
pub fn crc32(data: &[u8]) -> u32 {
    let table = crc32_table();
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// DOS 日期/时间（ZIP 头里用的老格式，1980 起算）。
fn dos_time() -> (u16, u16) {
    // 用本地时间，方便用户按「自己机器的时间」在压缩包里排序。
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetLocalTime(st: *mut SystemTime);
        }
        let mut st = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        let year = st.year.max(1980);
        let date = ((year - 1980) << 9) | ((st.month.min(12)) << 5) | st.day.min(31);
        let time = ((st.hour.min(23)) << 11) | ((st.minute.min(59)) << 5) | (st.second.min(59) / 2);
        (date, time)
    }
    #[cfg(not(windows))]
    {
        (0x21, 0)
    }
}

struct Entry {
    name: String,
    crc: u32,
    size: u32,
    packed_size: u32,
    method: u16,
    offset: u32,
}

/// 顺序写入的 ZIP 打包器。`add_file` / `add_dir` 交替调用即可。
pub struct ZipWriter<W: Write> {
    out: W,
    entries: Vec<Entry>,
    offset: u32,
    date: u16,
    time: u16,
}

impl<W: Write> ZipWriter<W> {
    pub fn new(out: W) -> Self {
        let (date, time) = dos_time();
        Self { out, entries: Vec::new(), offset: 0, date, time }
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.offset += bytes.len() as u32;
        Ok(())
    }

    /// 加一个文件。`name` 里的 `/` 会被当目录分隔（ZIP 约定）。
    pub fn add_file(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        if data.len() > u32::MAX as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "单文件超过 4 GB"));
        }
        let name = name.replace('\\', "/");
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let offset = self.offset;
        let compressed = if data.len() >= 64
            && ![".png", ".jpg", ".jpeg"]
                .iter()
                .any(|ext| name.to_ascii_lowercase().ends_with(ext))
        {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(data)?;
            Some(encoder.finish()?).filter(|v| v.len() < data.len())
        } else {
            None
        };
        let method: u16 = if compressed.is_some() { 8 } else { 0 };
        let payload = compressed.as_deref().unwrap_or(data);
        let packed_size = payload.len() as u32;

        let mut head = Vec::with_capacity(30 + name_bytes.len());
        head.extend_from_slice(&0x0403_4B50u32.to_le_bytes()); // 本地文件头签名
        head.extend_from_slice(&20u16.to_le_bytes()); // 解压所需版本
        head.extend_from_slice(&0x0800u16.to_le_bytes()); // 标志：文件名 UTF-8
        head.extend_from_slice(&method.to_le_bytes());
        head.extend_from_slice(&self.time.to_le_bytes());
        head.extend_from_slice(&self.date.to_le_bytes());
        head.extend_from_slice(&crc.to_le_bytes());
        head.extend_from_slice(&packed_size.to_le_bytes());
        head.extend_from_slice(&size.to_le_bytes());
        head.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        head.extend_from_slice(&0u16.to_le_bytes()); // extra 长度
        head.extend_from_slice(name_bytes);
        self.put(&head)?;
        self.put(payload)?;

        self.entries.push(Entry { name, crc, size, packed_size, method, offset });
        Ok(())
    }

    /// 加一个目录条目。空目录在解压后才会存在，所以显式写一条。
    pub fn add_dir(&mut self, name: &str) -> io::Result<()> {
        let name = format!("{}/", name.trim_end_matches('/').replace('\\', "/"));
        self.add_file(&name, &[])
    }

    /// 写中央目录并收尾。调用后 `self.out` 仍然可用（会被 flush）。
    pub fn finish(mut self) -> io::Result<W> {
        let cd_start = self.offset;
        let entries = std::mem::take(&mut self.entries);
        for e in &entries {
            let name_bytes = e.name.as_bytes();
            let mut head = Vec::with_capacity(46 + name_bytes.len());
            head.extend_from_slice(&0x0201_4B50u32.to_le_bytes()); // 中央目录签名
            head.extend_from_slice(&20u16.to_le_bytes()); // 创建者版本
            head.extend_from_slice(&20u16.to_le_bytes()); // 解压所需版本
            head.extend_from_slice(&0x0800u16.to_le_bytes());
            head.extend_from_slice(&e.method.to_le_bytes());
            head.extend_from_slice(&self.time.to_le_bytes());
            head.extend_from_slice(&self.date.to_le_bytes());
            head.extend_from_slice(&e.crc.to_le_bytes());
            head.extend_from_slice(&e.packed_size.to_le_bytes());
            head.extend_from_slice(&e.size.to_le_bytes());
            head.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            head.extend_from_slice(&0u16.to_le_bytes()); // extra
            head.extend_from_slice(&0u16.to_le_bytes()); // comment
            head.extend_from_slice(&0u16.to_le_bytes()); // 起始磁盘
            head.extend_from_slice(&0u16.to_le_bytes()); // 内部属性
            head.extend_from_slice(&0u32.to_le_bytes()); // 外部属性
            head.extend_from_slice(&e.offset.to_le_bytes());
            head.extend_from_slice(name_bytes);
            self.put(&head)?;
        }
        let cd_size = self.offset - cd_start;

        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // 本磁盘号
        eocd.extend_from_slice(&0u16.to_le_bytes()); // 中央目录起始磁盘
        eocd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&cd_size.to_le_bytes());
        eocd.extend_from_slice(&cd_start.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes()); // 注释长度
        self.put(&eocd)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deflate_roundtrip_and_headers_agree() {
        use std::io::Read;
        let data = "重复日志行\n".repeat(10000);
        let mut z = ZipWriter::new(Vec::new());
        z.add_file("log", data.as_bytes()).unwrap();
        let bytes = z.finish().unwrap();
        assert!(bytes.len() < data.len() / 10);
        let cd = 33 + u32::from_le_bytes(bytes[18..22].try_into().unwrap()) as usize;
        assert_eq!(&bytes[8..10], &[8, 0]);
        assert_eq!(&bytes[8..26], &bytes[cd + 10..cd + 28]);
        let mut decoded = String::new();
        flate2::read::DeflateDecoder::new(&bytes[33..cd])
            .read_to_string(&mut decoded)
            .unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn crc32_matches_known_vectors() {
        // 标准测试向量：空串 0， "123456789" 0xCBF43926。
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"hello"), 0x3610_A686);
    }

    #[test]
    fn zip_has_local_header_and_eocd() {
        let mut z = ZipWriter::new(Vec::new());
        z.add_file("report.txt", b"hello").unwrap();
        z.add_dir("app_logs").unwrap();
        let out = z.finish().unwrap();
        assert_eq!(&out[0..4], &0x0403_4B50u32.to_le_bytes());
        let tail = &out[out.len() - 22..];
        assert_eq!(&tail[0..4], &0x0605_4B50u32.to_le_bytes());
        // 条目数 2
        assert_eq!(u16::from_le_bytes([tail[10], tail[11]]), 2);
        // 文件名在字节流里
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("report.txt"));
        assert!(s.contains("app_logs/"));
    }

    #[test]
    fn utf8_names_are_flagged() {
        let mut z = ZipWriter::new(Vec::new());
        z.add_file("反馈包/报告.txt", b"x").unwrap();
        let out = z.finish().unwrap();
        // 本地头 flags 在 offset 6..8
        assert_eq!(u16::from_le_bytes([out[6], out[7]]) & 0x0800, 0x0800);
        assert!(String::from_utf8_lossy(&out).contains("反馈包/报告.txt"));
    }
}
