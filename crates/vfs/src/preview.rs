use std::io::Read;
use std::path::Path;

use crate::error::{VfsError, VfsResult};

/// 文本预览结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPreview {
    /// 已解码的文本（UTF-8；不完整的多字节序列会被截掉，不会出现乱码替换符）。
    pub text: String,
    /// 是否因为达到上限而被截断。
    pub truncated: bool,
    /// 前 8KB 含 NUL 字节，判定为二进制。
    pub is_binary: bool,
}

/// 读取文件前缀用于预览。
///
/// 约束：
/// - 最多读 `max_bytes`，绝不整文件读入；
/// - 在 UTF-8 字符边界截断；
/// - 前 8KB 出现 NUL 即判为二进制，不解码。
pub fn read_text_prefix(path: &Path, max_bytes: usize) -> VfsResult<TextPreview> {
    let max_bytes = max_bytes.max(1);
    let mut file = std::fs::File::open(path).map_err(|e| VfsError::from_io(&e))?;

    let mut buf = vec![0u8; max_bytes];
    let mut read = 0usize;
    while read < max_bytes {
        match file.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(VfsError::from_io(&e)),
        }
    }
    buf.truncate(read);

    let is_binary = buf.iter().take(8192).any(|&b| b == 0);
    let truncated = read == max_bytes;

    if is_binary {
        return Ok(TextPreview {
            text: String::new(),
            truncated,
            is_binary: true,
        });
    }

    let text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            String::from_utf8_lossy(&e.into_bytes()[..valid]).into_owned()
        }
    };

    Ok(TextPreview { text, truncated, is_binary })
}
