//! Length-prefixed postcard messages on the control stream.

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest control message accepted. Clipboard text is the only big one.
pub const MAX_MESSAGE: usize = 4 << 20;

#[derive(Debug, thiserror::Error)]
pub enum FramingError {
    #[error("stream closed")]
    Closed,
    #[error("message of {0} bytes is over the {MAX_MESSAGE} byte limit")]
    TooLarge(usize),
    #[error("bad message: {0}")]
    Decode(#[from] postcard::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, FramingError> {
    let body = postcard::to_stdvec(msg)?;
    if body.len() > MAX_MESSAGE {
        return Err(FramingError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub async fn write<T: Serialize, W: AsyncWrite + Unpin>(
    w: &mut W,
    msg: &T,
) -> Result<(), FramingError> {
    w.write_all(&encode(msg)?).await?;
    Ok(())
}

/// Reads one message. [`FramingError::Closed`] if the stream ended cleanly
/// between messages.
pub async fn read<T: DeserializeOwned, R: AsyncRead + Unpin>(r: &mut R) -> Result<T, FramingError> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(FramingError::Closed);
        }
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(FramingError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hopper_proto::{ClientMessage, HostMessage, HostStats};

    #[tokio::test]
    async fn round_trip_over_a_pipe() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        write(&mut a, &ClientMessage::Ping { client_time_us: 42 })
            .await
            .unwrap();
        write(
            &mut a,
            &HostMessage::Stats(HostStats {
                fps: 60.0,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        drop(a);
        assert_eq!(
            read::<ClientMessage, _>(&mut b).await.unwrap(),
            ClientMessage::Ping { client_time_us: 42 }
        );
        assert!(
            matches!(read::<HostMessage, _>(&mut b).await.unwrap(), HostMessage::Stats(s) if s.fps == 60.0)
        );
        assert!(matches!(
            read::<HostMessage, _>(&mut b).await,
            Err(FramingError::Closed)
        ));
    }

    #[tokio::test]
    async fn rejects_oversized_length() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(u32::MAX).to_le_bytes()).await.unwrap();
        assert!(matches!(
            read::<ClientMessage, _>(&mut b).await,
            Err(FramingError::TooLarge(_))
        ));
    }
}
