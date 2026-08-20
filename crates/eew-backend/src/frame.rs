//! Bounded length-prefixed framing over any local byte stream.
//!
//! The protocol is logical and says nothing about bytes; this is the byte
//! layer, kept deliberately small and separate so the transport can change
//! without the contract changing.
//!
//! One frame is a four-byte big-endian length followed by that many bytes of
//! UTF-8 JSON. The length is checked against the negotiated maximum *before*
//! anything is allocated, which is the whole reason the length goes first: a
//! reader that allocates what a header claims is a reader that can be made to
//! exhaust memory by anything that can connect to it.

use std::io;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The frame header is a `u32` length.
pub const LENGTH_PREFIX_BYTES: usize = 4;

/// The largest frame accepted when no smaller bound has been negotiated.
///
/// A ceiling rather than a target. The negotiated limit from the server hello
/// is normally lower, and this exists so a reader is bounded before a hello has
/// been exchanged at all.
pub const DEFAULT_MAX_FRAME_BYTES: u32 = 16 * 1024 * 1024;

/// Why a frame could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("the peer closed the stream")]
    Closed,
    #[error("frame declares {declared} bytes, over the {maximum} byte limit")]
    TooLarge { declared: u32, maximum: u32 },
    #[error("frame declares zero bytes")]
    Empty,
    #[error("frame is not valid UTF-8")]
    NotUtf8,
    #[error("frame is not valid JSON: {reason}")]
    NotJson { reason: String },
    #[error("input/output: {0}")]
    Io(#[from] io::Error),
}

impl FrameError {
    /// Whether the stream can carry on after this.
    ///
    /// A malformed frame is fatal to the *stream*, not merely to the message:
    /// once a length header cannot be trusted there is no way to find where
    /// the next frame begins, and guessing would resynchronise onto arbitrary
    /// bytes. Only a well-formed frame carrying bad JSON leaves the framing
    /// intact.
    #[must_use]
    pub const fn stream_is_resumable(&self) -> bool {
        matches!(self, Self::NotJson { .. })
    }
}

/// Writes one message as a length-prefixed JSON frame.
///
/// # Errors
///
/// Returns [`FrameError`] when the message will not serialize, exceeds
/// `maximum`, or the stream fails.
pub async fn write_frame<W, T>(writer: &mut W, message: &T, maximum: u32) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let body = serde_json::to_vec(message).map_err(|error| FrameError::NotJson {
        reason: error.to_string(),
    })?;
    let declared = u32::try_from(body.len()).map_err(|_| FrameError::TooLarge {
        declared: u32::MAX,
        maximum,
    })?;
    if declared > maximum {
        return Err(FrameError::TooLarge { declared, maximum });
    }
    // Header and body in one write, so a reader never sees a length whose body
    // is still in flight behind a flush that has not happened.
    let mut framed = Vec::with_capacity(LENGTH_PREFIX_BYTES + body.len());
    framed.extend_from_slice(&declared.to_be_bytes());
    framed.extend_from_slice(&body);
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one length-prefixed JSON frame.
///
/// # Errors
///
/// Returns [`FrameError`] when the stream closes, the declared length is
/// unacceptable, or the body is not the expected message.
pub async fn read_frame<R, T>(reader: &mut R, maximum: u32) -> Result<T, FrameError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut header = [0_u8; LENGTH_PREFIX_BYTES];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::Closed);
        }
        Err(error) => return Err(FrameError::Io(error)),
    }
    let declared = u32::from_be_bytes(header);
    if declared == 0 {
        return Err(FrameError::Empty);
    }
    // Checked before allocating. A peer that can make this reader allocate what
    // its header claims can exhaust the process with one small write.
    if declared > maximum {
        return Err(FrameError::TooLarge { declared, maximum });
    }
    let mut body = vec![0_u8; declared as usize];
    match reader.read_exact(&mut body).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::Closed);
        }
        Err(error) => return Err(FrameError::Io(error)),
    }
    let text = std::str::from_utf8(&body).map_err(|_| FrameError::NotUtf8)?;
    serde_json::from_str(text).map_err(|error| FrameError::NotJson {
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        DEFAULT_MAX_FRAME_BYTES, FrameError, LENGTH_PREFIX_BYTES, read_frame, write_frame,
    };
    use serde::{Deserialize, Serialize};
    use std::io::Cursor;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Message {
        value: String,
    }

    #[tokio::test]
    async fn a_frame_round_trips() {
        let message = Message {
            value: "hello".to_owned(),
        };
        let mut buffer = Vec::new();
        write_frame(&mut buffer, &message, DEFAULT_MAX_FRAME_BYTES)
            .await
            .expect("written");
        let mut cursor = Cursor::new(buffer);
        let read: Message = read_frame(&mut cursor, DEFAULT_MAX_FRAME_BYTES)
            .await
            .expect("read");
        assert_eq!(read, message);
    }

    #[tokio::test]
    async fn several_frames_read_back_in_order() {
        let mut buffer = Vec::new();
        for value in ["one", "two", "three"] {
            write_frame(
                &mut buffer,
                &Message {
                    value: value.to_owned(),
                },
                DEFAULT_MAX_FRAME_BYTES,
            )
            .await
            .expect("written");
        }
        let mut cursor = Cursor::new(buffer);
        for value in ["one", "two", "three"] {
            let read: Message = read_frame(&mut cursor, DEFAULT_MAX_FRAME_BYTES)
                .await
                .expect("read");
            assert_eq!(read.value, value);
        }
        // And then the stream ends cleanly rather than blocking or erroring.
        assert!(matches!(
            read_frame::<_, Message>(&mut cursor, DEFAULT_MAX_FRAME_BYTES).await,
            Err(FrameError::Closed)
        ));
    }

    #[tokio::test]
    async fn an_oversized_declaration_is_refused_before_allocating() {
        // Four gigabytes claimed, four bytes sent. A reader that trusted the
        // header would try to allocate it.
        let mut framed = Vec::new();
        framed.extend_from_slice(&u32::MAX.to_be_bytes());
        let mut cursor = Cursor::new(framed);
        assert!(matches!(
            read_frame::<_, Message>(&mut cursor, 1024).await,
            Err(FrameError::TooLarge {
                declared: u32::MAX,
                maximum: 1024
            })
        ));
    }

    #[tokio::test]
    async fn a_truncated_body_is_a_closed_stream_not_a_partial_message() {
        let mut framed = Vec::new();
        framed.extend_from_slice(&64_u32.to_be_bytes());
        framed.extend_from_slice(b"{\"value\":\"tr");
        let mut cursor = Cursor::new(framed);
        assert!(matches!(
            read_frame::<_, Message>(&mut cursor, 1024).await,
            Err(FrameError::Closed)
        ));
    }

    #[tokio::test]
    async fn a_zero_length_frame_is_refused() {
        let mut cursor = Cursor::new(0_u32.to_be_bytes().to_vec());
        assert!(matches!(
            read_frame::<_, Message>(&mut cursor, 1024).await,
            Err(FrameError::Empty)
        ));
    }

    #[tokio::test]
    async fn bad_json_leaves_the_framing_usable_and_bad_framing_does_not() {
        let body = b"{not json}";
        let mut framed = Vec::new();
        framed.extend_from_slice(&u32::try_from(body.len()).expect("small").to_be_bytes());
        framed.extend_from_slice(body);
        // A second, valid frame behind it: the reader must still find it.
        write_frame(
            &mut framed,
            &Message {
                value: "after".to_owned(),
            },
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await
        .expect("written");

        let mut cursor = Cursor::new(framed);
        let error = read_frame::<_, Message>(&mut cursor, DEFAULT_MAX_FRAME_BYTES)
            .await
            .expect_err("bad json");
        assert!(error.stream_is_resumable());
        let recovered: Message = read_frame(&mut cursor, DEFAULT_MAX_FRAME_BYTES)
            .await
            .expect("the next frame is still findable");
        assert_eq!(recovered.value, "after");

        // An oversized header is not resumable: nothing in the stream says
        // where the next frame starts.
        assert!(
            !FrameError::TooLarge {
                declared: 10,
                maximum: 1
            }
            .stream_is_resumable()
        );
    }

    #[tokio::test]
    async fn a_message_over_the_limit_is_refused_at_the_writer() {
        let big = Message {
            value: "x".repeat(2048),
        };
        let mut buffer = Vec::new();
        assert!(matches!(
            write_frame(&mut buffer, &big, 1024).await,
            Err(FrameError::TooLarge { maximum: 1024, .. })
        ));
        // Nothing was written: a refused message must not leave a partial
        // frame that the peer would then try to parse.
        assert!(buffer.len() < LENGTH_PREFIX_BYTES);
    }
}
