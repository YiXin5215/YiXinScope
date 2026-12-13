//! 长度前缀帧编解码。

use std::io::{Read, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// 单帧上限。合约清单是全协议里最大的消息，留足余量但仍要防止对端发疯。
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("帧长度 {size} 超过上限 {MAX_FRAME_BYTES}")]
    TooLarge { size: usize },
    #[error("对端关闭连接")]
    Closed,
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 编解码失败：{0}")]
    Json(#[from] serde_json::Error),
}

/// 写一帧并立即刷出。控制帧必须即时可见，不做缓冲合并。
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), FrameError> {
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            size: payload.len(),
        });
    }
    writer.write_all(&(payload.len() as u32).to_be_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

/// 读一帧。对端在帧边界前关闭连接返回 [`FrameError::Closed`]，便于区分正常退出。
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, FrameError> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(FrameError::Closed),
        Err(e) => return Err(FrameError::Io(e)),
    }
    let size = u32::from_be_bytes(header) as usize;
    if size > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge { size });
    }
    let mut payload = vec![0u8; size];
    reader.read_exact(&mut payload)?;
    Ok(serde_json::from_slice(&payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        name: String,
        value: u64,
    }

    #[test]
    fn 往返编解码保持原值() {
        let original = Sample {
            name: "rb2601".into(),
            value: 42,
        };
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &original).expect("写帧");
        let decoded: Sample = read_frame(&mut buffer.as_slice()).expect("读帧");
        assert_eq!(decoded, original);
    }

    #[test]
    fn 帧边界前关闭连接返回关闭错误() {
        let mut buffer = Vec::new();
        write_frame(
            &mut buffer,
            &Sample {
                name: "x".into(),
                value: 1,
            },
        )
        .expect("写帧");
        // 截断最后一字节：读 payload 时 EOF 属于异常，不是正常关闭。
        buffer.pop();
        let result: Result<Sample, _> = read_frame(&mut buffer.as_slice());
        assert!(matches!(result, Err(FrameError::Io(_))));
    }

    #[test]
    fn 空输入视为正常关闭() {
        let result: Result<Sample, _> = read_frame(&mut std::io::empty());
        assert!(matches!(result, Err(FrameError::Closed)));
    }

    #[test]
    fn 超长帧被拒绝() {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes());
        let result: Result<Sample, _> = read_frame(&mut buffer.as_slice());
        assert!(matches!(result, Err(FrameError::TooLarge { .. })));
    }
}
