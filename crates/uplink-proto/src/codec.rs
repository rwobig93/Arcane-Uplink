//! Length-prefixed frame codec shared by every transport backend.
//!
//! Wire format of one frame: `u32` little-endian payload length followed by
//! exactly that many payload bytes. Payloads are MessagePack documents (see
//! [`crate::envelope::Envelope`] for why MessagePack was chosen).

use std::io;

use serde::de::DeserializeOwned;
use serde::Serialize;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Default upper bound for a single frame after the handshake (8 MiB).
pub const DEFAULT_MAX_FRAME_LEN: u32 = 8 * 1024 * 1024;

/// Upper bound for handshake frames. Kept tiny because the handshake is
/// processed before a peer has been authorised.
pub const HANDSHAKE_MAX_FRAME_LEN: u32 = 4 * 1024;

/// Errors produced while reading, writing, encoding or decoding frames.
#[derive(Debug, Error)]
pub enum FrameError {
    #[error("frame of {len} bytes exceeds the {max} byte limit")]
    TooLarge { len: u64, max: u32 },
    #[error("connection closed in the middle of a frame")]
    Truncated,
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("failed to encode message: {0}")]
    Encode(#[from] rmp_serde::encode::Error),
    #[error("failed to decode message: {0}")]
    Decode(#[from] rmp_serde::decode::Error),
}

/// Reads and writes length-prefixed frames on any tokio
/// [`AsyncRead`]/[`AsyncWrite`] stream and (de)serialises MessagePack
/// payloads. Stateless apart from the frame size limit, so a single value can
/// be shared freely (`Copy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCodec {
    max_frame_len: u32,
}

impl Default for FrameCodec {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_FRAME_LEN)
    }
}

impl FrameCodec {
    pub const fn new(max_frame_len: u32) -> Self {
        Self { max_frame_len }
    }

    /// Codec with the small pre-authorisation limit used for the handshake.
    pub const fn handshake() -> Self {
        Self::new(HANDSHAKE_MAX_FRAME_LEN)
    }

    pub const fn max_frame_len(&self) -> u32 {
        self.max_frame_len
    }

    /// Reads one frame. Returns `Ok(None)` on a clean end-of-stream at a
    /// frame boundary and [`FrameError::Truncated`] if the stream ends
    /// mid-frame. Oversized frames are rejected from the length prefix alone,
    /// before any payload is buffered, and the payload buffer only grows as
    /// bytes actually arrive.
    pub async fn read_frame<R>(&self, reader: &mut R) -> Result<Option<Vec<u8>>, FrameError>
    where
        R: AsyncRead + Unpin + ?Sized,
    {
        let mut len_buf = [0u8; 4];
        let mut filled = 0;
        while filled < len_buf.len() {
            let n = reader.read(&mut len_buf[filled..]).await?;
            if n == 0 {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err(FrameError::Truncated)
                };
            }
            filled += n;
        }

        let len = u32::from_le_bytes(len_buf);
        if len > self.max_frame_len {
            return Err(FrameError::TooLarge {
                len: u64::from(len),
                max: self.max_frame_len,
            });
        }

        let initial_capacity = (len as usize).min(64 * 1024);
        let mut payload = Vec::with_capacity(initial_capacity);
        (&mut *reader)
            .take(u64::from(len))
            .read_to_end(&mut payload)
            .await?;
        if payload.len() != len as usize {
            return Err(FrameError::Truncated);
        }
        Ok(Some(payload))
    }

    /// Writes one frame (length prefix + payload) and flushes.
    pub async fn write_frame<W>(&self, writer: &mut W, payload: &[u8]) -> Result<(), FrameError>
    where
        W: AsyncWrite + Unpin + ?Sized,
    {
        let len = u32::try_from(payload.len())
            .ok()
            .filter(|len| *len <= self.max_frame_len)
            .ok_or(FrameError::TooLarge {
                len: payload.len() as u64,
                max: self.max_frame_len,
            })?;
        let mut buf = Vec::with_capacity(4 + payload.len());
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(payload);
        writer.write_all(&buf).await?;
        writer.flush().await?;
        Ok(())
    }

    /// Serialises `value` as MessagePack with named struct fields (so adding
    /// `#[serde(default)]` fields later stays wire compatible).
    pub fn encode<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, FrameError> {
        Ok(rmp_serde::to_vec_named(value)?)
    }

    pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, FrameError> {
        Ok(rmp_serde::from_slice(bytes)?)
    }

    /// Reads one frame and decodes it; `Ok(None)` on clean end-of-stream.
    pub async fn read_message<T, R>(&self, reader: &mut R) -> Result<Option<T>, FrameError>
    where
        T: DeserializeOwned,
        R: AsyncRead + Unpin + ?Sized,
    {
        match self.read_frame(reader).await? {
            Some(frame) => Ok(Some(Self::decode(&frame)?)),
            None => Ok(None),
        }
    }

    /// Encodes `value` and writes it as one frame.
    pub async fn write_message<T, W>(&self, writer: &mut W, value: &T) -> Result<(), FrameError>
    where
        T: Serialize + ?Sized,
        W: AsyncWrite + Unpin + ?Sized,
    {
        let payload = Self::encode(value)?;
        self.write_frame(writer, &payload).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        name: String,
        values: Vec<u32>,
    }

    #[tokio::test]
    async fn frames_round_trip_over_a_stream() {
        let codec = FrameCodec::default();
        let (mut a, mut b) = tokio::io::duplex(1024);
        let sample = Sample {
            name: "cpu".into(),
            values: vec![1, 2, 3],
        };
        codec.write_message(&mut a, &sample).await.unwrap();
        codec.write_frame(&mut a, b"").await.unwrap();
        drop(a);

        let decoded: Sample = codec.read_message(&mut b).await.unwrap().unwrap();
        assert_eq!(decoded, sample);
        assert_eq!(codec.read_frame(&mut b).await.unwrap(), Some(Vec::new()));
        assert!(codec.read_frame(&mut b).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn length_prefix_is_u32_little_endian() {
        let codec = FrameCodec::default();
        let mut out = Vec::new();
        codec.write_frame(&mut out, &[0xAA; 3]).await.unwrap();
        assert_eq!(out, vec![3, 0, 0, 0, 0xAA, 0xAA, 0xAA]);
    }

    #[tokio::test]
    async fn oversized_frames_are_rejected_on_read_and_write() {
        let codec = FrameCodec::new(8);
        let mut wire: &[u8] = &[9, 0, 0, 0, 1, 2, 3];
        assert!(matches!(
            codec.read_frame(&mut wire).await,
            Err(FrameError::TooLarge { len: 9, max: 8 })
        ));

        let mut out = Vec::new();
        assert!(matches!(
            codec.write_frame(&mut out, &[0; 9]).await,
            Err(FrameError::TooLarge { .. })
        ));
        assert!(out.is_empty());
    }

    #[tokio::test]
    async fn truncated_frames_are_reported() {
        let codec = FrameCodec::default();
        let mut short_prefix: &[u8] = &[5, 0];
        assert!(matches!(
            codec.read_frame(&mut short_prefix).await,
            Err(FrameError::Truncated)
        ));
        let mut short_payload: &[u8] = &[5, 0, 0, 0, 1, 2];
        assert!(matches!(
            codec.read_frame(&mut short_payload).await,
            Err(FrameError::Truncated)
        ));
    }

    #[test]
    fn garbage_payload_fails_to_decode() {
        assert!(matches!(
            FrameCodec::decode::<Sample>(&[0xC1]),
            Err(FrameError::Decode(_))
        ));
    }
}
