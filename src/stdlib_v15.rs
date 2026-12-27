//! 1.5 扩展标准库内核：位运算、精确 64 位整数、流式文件句柄、原子独占目录与流式 HTTP 下载。

use crate::permissions::PermissionSet;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAX_OPEN_FILE_HANDLES: usize = 256;
const MAX_STREAM_CHUNK_BYTES: usize = crate::stdlib::BYTES_MAX_VALUE_BYTES;

// ---------- 位运算（32 位确定性整数位操作） ----------

fn to_u32_bits(value: f64) -> Result<u32, String> {
    if !value.is_finite() || value.fract() != 0.0 {
        return Err("BIT_ARGUMENT：位运算参数须为有限整数".into());
    }
    if value < i32::MIN as f64 || value > u32::MAX as f64 {
        return Err("BIT_RANGE：位运算参数超出 32 位整数范围".into());
    }
    Ok(if value < 0.0 {
        (value as i32) as u32
    } else {
        value as u32
    })
}

fn to_shift_amount(value: f64) -> Result<u32, String> {
    if !value.is_finite() || value.fract() != 0.0 || !(0.0..=31.0).contains(&value) {
        return Err("BIT_SHIFT：位移位数须为 0..=31 的整数".into());
    }
    Ok(value as u32)
}

pub(crate) fn bit_and(a: f64, b: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)? & to_u32_bits(b)?) as f64)
}

pub(crate) fn bit_or(a: f64, b: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)? | to_u32_bits(b)?) as f64)
}

pub(crate) fn bit_xor(a: f64, b: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)? ^ to_u32_bits(b)?) as f64)
}

pub(crate) fn bit_not(a: f64) -> Result<f64, String> {
    Ok((!to_u32_bits(a)?) as f64)
}

pub(crate) fn bit_shl(a: f64, shift: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)?.wrapping_shl(to_shift_amount(shift)?)) as f64)
}

pub(crate) fn bit_shr(a: f64, shift: f64) -> Result<f64, String> {
    Ok(((to_u32_bits(a)? as i32).wrapping_shr(to_shift_amount(shift)?)) as f64)
}

pub(crate) fn bit_ushr(a: f64, shift: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)?.wrapping_shr(to_shift_amount(shift)?)) as f64)
}

pub(crate) fn bit_rotl(a: f64, shift: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)?.rotate_left(to_shift_amount(shift)?)) as f64)
}

pub(crate) fn bit_rotr(a: f64, shift: f64) -> Result<f64, String> {
    Ok((to_u32_bits(a)?.rotate_right(to_shift_amount(shift)?)) as f64)
}

// ---------- 精确 64 位有符号整数（十进制文字无损表示） ----------

fn parse_i64_str(text: &str) -> Result<i64, String> {
    let trimmed = text.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return i64::from_str_radix(hex, 16)
            .map_err(|_| format!("INT64_PARSE：无法将“{text}”解析为 64 位整数"));
    }
    trimmed
        .parse::<i64>()
        .map_err(|_| format!("INT64_PARSE：无法将“{text}”解析为 64 位整数"))
}

fn parse_i64_shift(value: f64) -> Result<u32, String> {
    if !value.is_finite() || value.fract() != 0.0 || !(0.0..=63.0).contains(&value) {
        return Err("INT64_SHIFT：64 位整数位移须为 0..=63 的整数".into());
    }
    Ok(value as u32)
}

pub(crate) fn int64_parse(text: &str) -> Result<String, String> {
    Ok(parse_i64_str(text)?.to_string())
}

pub(crate) fn int64_from_number(value: f64) -> Result<String, String> {
    if !value.is_finite() || value.fract() != 0.0 {
        return Err("INT64_PARSE：数值须为有限整数".into());
    }
    if value < i64::MIN as f64 || value >= 9_223_372_036_854_775_808.0 {
        return Err("INT64_OVERFLOW：数值超出 64 位有符号整数范围".into());
    }
    Ok((value as i64).to_string())
}

pub(crate) fn int64_add(a: &str, b: &str) -> Result<String, String> {
    let left = parse_i64_str(a)?;
    let right = parse_i64_str(b)?;
    left.checked_add(right)
        .map(|v| v.to_string())
        .ok_or_else(|| "INT64_OVERFLOW：64 位整数加法溢出".into())
}

pub(crate) fn int64_sub(a: &str, b: &str) -> Result<String, String> {
    let left = parse_i64_str(a)?;
    let right = parse_i64_str(b)?;
    left.checked_sub(right)
        .map(|v| v.to_string())
        .ok_or_else(|| "INT64_OVERFLOW：64 位整数减法溢出".into())
}

pub(crate) fn int64_mul(a: &str, b: &str) -> Result<String, String> {
    let left = parse_i64_str(a)?;
    let right = parse_i64_str(b)?;
    left.checked_mul(right)
        .map(|v| v.to_string())
        .ok_or_else(|| "INT64_OVERFLOW：64 位整数乘法溢出".into())
}

pub(crate) fn int64_div(a: &str, b: &str) -> Result<String, String> {
    let left = parse_i64_str(a)?;
    let right = parse_i64_str(b)?;
    if right == 0 {
        return Err("INT64_DIV_ZERO：64 位整数不可除以零".into());
    }
    left.checked_div(right)
        .map(|v| v.to_string())
        .ok_or_else(|| "INT64_OVERFLOW：64 位整数除法溢出".into())
}

pub(crate) fn int64_rem(a: &str, b: &str) -> Result<String, String> {
    let left = parse_i64_str(a)?;
    let right = parse_i64_str(b)?;
    if right == 0 {
        return Err("INT64_DIV_ZERO：64 位整数不可对零取模".into());
    }
    left.checked_rem(right)
        .map(|v| v.to_string())
        .ok_or_else(|| "INT64_OVERFLOW：64 位整数取模溢出".into())
}

pub(crate) fn int64_cmp(a: &str, b: &str) -> Result<f64, String> {
    let left = parse_i64_str(a)?;
    let right = parse_i64_str(b)?;
    Ok(match left.cmp(&right) {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    })
}

pub(crate) fn int64_and(a: &str, b: &str) -> Result<String, String> {
    Ok((parse_i64_str(a)? & parse_i64_str(b)?).to_string())
}

pub(crate) fn int64_or(a: &str, b: &str) -> Result<String, String> {
    Ok((parse_i64_str(a)? | parse_i64_str(b)?).to_string())
}

pub(crate) fn int64_xor(a: &str, b: &str) -> Result<String, String> {
    Ok((parse_i64_str(a)? ^ parse_i64_str(b)?).to_string())
}

pub(crate) fn int64_shl(a: &str, shift: f64) -> Result<String, String> {
    Ok(parse_i64_str(a)?
        .wrapping_shl(parse_i64_shift(shift)?)
        .to_string())
}

pub(crate) fn int64_shr(a: &str, shift: f64) -> Result<String, String> {
    Ok(parse_i64_str(a)?
        .wrapping_shr(parse_i64_shift(shift)?)
        .to_string())
}

// ---------- 原子独占目录创建 & 流式文件句柄表 ----------

pub(crate) fn file_create_dir_exclusive(
    path: &str,
    permissions: &PermissionSet,
) -> Result<(), String> {
    let resolved = Path::new(path);
    permissions
        .check_file(resolved)
        .map_err(|err| err.to_string())?;
    std::fs::create_dir(resolved).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            format!("FILE_EXISTS：目录“{path}”已存在")
        } else {
            format!("FILE_IO：创建目录“{path}”失败：{error}")
        }
    })
}

pub(crate) struct FileStreamTable {
    next_id: u64,
    handles: HashMap<u64, File>,
}

impl Default for FileStreamTable {
    fn default() -> Self {
        Self {
            next_id: 1,
            handles: HashMap::new(),
        }
    }
}

impl FileStreamTable {
    pub(crate) fn open(
        &mut self,
        path: &str,
        mode: &str,
        permissions: &PermissionSet,
    ) -> Result<u64, String> {
        if self.handles.len() >= MAX_OPEN_FILE_HANDLES {
            return Err(format!(
                "FILE_LIMIT：同时打开的流式文件句柄不得超过 {MAX_OPEN_FILE_HANDLES} 个"
            ));
        }
        let resolved = Path::new(path);
        permissions
            .check_file(resolved)
            .map_err(|err| err.to_string())?;
        let mut opts = OpenOptions::new();
        match mode.trim() {
            "r" | "读" => {
                opts.read(true);
            }
            "w" | "写" => {
                opts.write(true).create(true).truncate(true);
            }
            "a" | "追加" => {
                opts.write(true).create(true).append(true);
            }
            "rw" | "r+" | "读写" => {
                opts.read(true).write(true).create(true);
            }
            other => {
                return Err(format!(
                    "FILE_MODE：不支持的打开模式“{other}”，可用：读/写/追加/读写（或 r/w/a/rw）"
                ));
            }
        }
        let file = opts
            .open(resolved)
            .map_err(|error| format!("FILE_IO：打开文件“{path}”失败：{error}"))?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.handles.insert(id, file);
        Ok(id)
    }

    pub(crate) fn read(&mut self, handle_id: u64, max_bytes: usize) -> Result<Vec<u8>, String> {
        let cap = max_bytes.min(MAX_STREAM_CHUNK_BYTES);
        let file = self
            .handles
            .get_mut(&handle_id)
            .ok_or_else(|| format!("FILE_HANDLE：文件句柄 {handle_id} 无效或已关闭"))?;
        let mut buf = vec![0u8; cap];
        let n = file
            .read(&mut buf)
            .map_err(|error| format!("FILE_IO：流式读取失败：{error}"))?;
        buf.truncate(n);
        Ok(buf)
    }

    pub(crate) fn write(&mut self, handle_id: u64, bytes: &[u8]) -> Result<u64, String> {
        let file = self
            .handles
            .get_mut(&handle_id)
            .ok_or_else(|| format!("FILE_HANDLE：文件句柄 {handle_id} 无效或已关闭"))?;
        file.write_all(bytes)
            .map_err(|error| format!("FILE_IO：流式写入失败：{error}"))?;
        Ok(bytes.len() as u64)
    }

    pub(crate) fn seek(
        &mut self,
        handle_id: u64,
        offset: i64,
        whence: &str,
    ) -> Result<u64, String> {
        let file = self
            .handles
            .get_mut(&handle_id)
            .ok_or_else(|| format!("FILE_HANDLE：文件句柄 {handle_id} 无效或已关闭"))?;
        let seek_from = match whence.trim() {
            "开始" | "start" => {
                let pos = u64::try_from(offset)
                    .map_err(|_| "FILE_SEEK：从文件开头定位的偏移不可为负数".to_owned())?;
                SeekFrom::Start(pos)
            }
            "当前" | "current" => SeekFrom::Current(offset),
            "末尾" | "end" => SeekFrom::End(offset),
            other => {
                return Err(format!(
                    "FILE_SEEK：不支持的定位基准“{other}”，可用：开始/当前/末尾"
                ));
            }
        };
        file.seek(seek_from)
            .map_err(|error| format!("FILE_IO：文件流定位失败：{error}"))
    }

    pub(crate) fn flush(&mut self, handle_id: u64) -> Result<(), String> {
        let file = self
            .handles
            .get_mut(&handle_id)
            .ok_or_else(|| format!("FILE_HANDLE：文件句柄 {handle_id} 无效或已关闭"))?;
        file.flush()
            .map_err(|error| format!("FILE_IO：刷新文件流失败：{error}"))
    }

    pub(crate) fn close(&mut self, handle_id: u64) -> Result<(), String> {
        let mut file = self
            .handles
            .remove(&handle_id)
            .ok_or_else(|| format!("FILE_HANDLE：文件句柄 {handle_id} 无效或已关闭"))?;
        file.flush()
            .map_err(|error| format!("FILE_IO：关闭前刷新文件流失败：{error}"))
    }
}
