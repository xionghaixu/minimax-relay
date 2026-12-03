// desktop/asar.rs - 极简只读 Electron app.asar 索引读取器（零外部依赖，仅按需读取几 KB 关键文件）
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::Value;

const MAX_HEADER_JSON_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;

pub struct AsarReader {
    file: File,
    header: Value,
    base_offset: u64,
}

impl AsarReader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("无法打开 app.asar: {}", path.display()))?;
        let mut prefix = [0u8; 16];
        file.read_exact(&mut prefix)
            .context("app.asar 头部不足 16 字节")?;
        let header_size = u32::from_le_bytes(prefix[4..8].try_into().unwrap()) as u64;
        let json_size = u32::from_le_bytes(prefix[12..16].try_into().unwrap()) as usize;
        if json_size == 0 || json_size > MAX_HEADER_JSON_BYTES {
            bail!("app.asar 索引头尺寸异常: {json_size}");
        }
        let mut json_buf = vec![0u8; json_size];
        file.read_exact(&mut json_buf)
            .context("读取 app.asar 索引头失败")?;
        let header: Value =
            serde_json::from_slice(&json_buf).context("app.asar 索引头不是合法 JSON")?;
        Ok(Self {
            file,
            header,
            base_offset: 8 + header_size,
        })
    }

    pub fn read_text(&mut self, rel_path: &str) -> Result<String> {
        let mut cur = &self.header;
        for seg in rel_path.split('/').filter(|s| !s.is_empty()) {
            cur = cur
                .get("files")
                .and_then(|f| f.get(seg))
                .with_context(|| format!("app.asar 中缺少路径: {rel_path}"))?;
        }
        let offset_val = cur
            .get("offset")
            .with_context(|| format!("app.asar 条目缺少 offset（可能为 unpacked）: {rel_path}"))?;
        let offset: u64 = match offset_val {
            Value::String(s) => s.parse().context("offset 非法数字")?,
            Value::Number(n) => n.as_u64().context("offset 非法整数")?,
            _ => bail!("offset 类型不支持"),
        };
        let size = cur
            .get("size")
            .and_then(Value::as_u64)
            .context("app.asar 条目缺少 size")? as usize;
        if size > MAX_ENTRY_BYTES {
            bail!("app.asar 条目过大 ({size} bytes): {rel_path}");
        }
        self.file
            .seek(SeekFrom::Start(self.base_offset + offset))
            .context("seek app.asar 失败")?;
        let mut buf = vec![0u8; size];
        self.file
            .read_exact(&mut buf)
            .with_context(|| format!("读取 app.asar 条目失败: {rel_path}"))?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::AsarReader;
    use std::io::Write;

    #[test]
    fn reads_entry_from_synthetic_asar() {
        let body = br#"{"name":"@mmx-agent/electron","version":"3.1.22"}"#;
        let header_json = format!(
            r#"{{"files":{{"package.json":{{"size":{},"offset":"0"}}}}}}"#,
            body.len()
        );
        let json_bytes = header_json.as_bytes();
        // Electron pickle: [4][header_size][string_header_size][json_len][json][padding]
        let pad = (4 - (json_bytes.len() % 4)) % 4;
        let str_size = (json_bytes.len() + pad) as u32;
        let header_size = str_size + 8;

        let mut path = std::env::temp_dir();
        path.push(format!(
            "minimax_relay_test_{}.asar",
            uuid::Uuid::new_v4().simple()
        ));
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(&4u32.to_le_bytes()).unwrap();
            f.write_all(&header_size.to_le_bytes()).unwrap();
            f.write_all(&(str_size + 4).to_le_bytes()).unwrap();
            f.write_all(&(json_bytes.len() as u32).to_le_bytes())
                .unwrap();
            f.write_all(json_bytes).unwrap();
            f.write_all(&vec![0u8; pad]).unwrap();
            f.write_all(body).unwrap();
        }
        let mut reader = AsarReader::open(&path).expect("open");
        let txt = reader.read_text("package.json").expect("read");
        assert!(txt.contains("3.1.22"));
        let _ = std::fs::remove_file(&path);
    }
}
