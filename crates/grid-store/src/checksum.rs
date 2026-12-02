//! 校验和公共编码：8 字节大端长度前缀拼接与 SHA-256 小写十六进制。

use sha2::{Digest, Sha256};

/// 追加「8 字节无符号大端长度 + 字段字节」到校验输入。
pub(crate) fn push_field(buf: &mut Vec<u8>, field: &[u8]) {
    buf.extend_from_slice(&(field.len() as u64).to_be_bytes());
    buf.extend_from_slice(field);
}

/// 对已按锁定顺序拼接的字节流计算 SHA-256，返回小写十六进制。
pub(crate) fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in &digest[..] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
