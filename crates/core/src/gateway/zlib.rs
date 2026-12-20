//! Discord zlib-stream decompressor (one zlib context per connection).

use super::ready_split::{ReadyGuilds, ReadySplit};
use flate2::{Decompress, FlushDecompress, Status};
use std::fmt;
use std::time::{Duration, Instant};

const SUFFIX: [u8; 4] = [0x00, 0x00, 0xFF, 0xFF];
const OUT_INITIAL: usize = 8 * 1024;
/// From this size on, a READY is converted while it is inflated, with a
/// window of this many bytes instead of the whole message.
const WINDOW: usize = 64 * 1024;
const MAX_COMPRESSED: usize = 8 << 20;
const MAX_DECOMPRESSED: usize = 16 << 20;
pub const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub enum ZlibError {
    Decompress(flate2::DecompressError),
    /// Inflate stopped without consuming the whole message.
    Incomplete,
    /// Message limit exceeded. Discard this stream and reconnect.
    TooLarge,
    /// No sync-flush suffix within the assembly window.
    Timeout,
}

impl fmt::Display for ZlibError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZlibError::Decompress(e) => write!(f, "zlib decompress error: {e}"),
            ZlibError::Incomplete => write!(f, "zlib message not fully consumed"),
            ZlibError::TooLarge => f.write_str("zlib message too large"),
            ZlibError::Timeout => f.write_str("zlib message assembly timed out"),
        }
    }
}

impl std::error::Error for ZlibError {}

pub struct ZlibStream {
    inflater: Decompress,
    input: Vec<u8>,
    output: Vec<u8>,
    frame_deadline: Option<Instant>,
    failure: Option<ZlibError>,
    guilds: ReadyGuilds,
}

impl Default for ZlibStream {
    fn default() -> Self {
        Self::new()
    }
}

impl ZlibStream {
    pub fn new() -> Self {
        Self {
            inflater: Decompress::new(true),
            input: Vec::new(),
            output: Vec::new(),
            frame_deadline: None,
            failure: None,
            guilds: Vec::new(),
        }
    }

    /// Schedule `check_frame_timeout` at this instant even if the socket goes silent.
    pub fn frame_deadline(&self) -> Option<Instant> {
        self.frame_deadline
    }

    /// The guilds taken out of the last message, if it was a large READY
    /// (its JSON then has `"guilds":[]`).
    pub fn take_guilds(&mut self) -> ReadyGuilds {
        std::mem::take(&mut self.guilds)
    }

    /// On error discard this stream and reconnect via `Session::on_close(None)`.
    pub fn check_frame_timeout(&mut self, now: Instant) -> Result<(), ZlibError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.frame_deadline.is_some_and(|end| now >= end) {
            return Err(self.invalidate(ZlibError::Timeout));
        }
        Ok(())
    }

    /// Feeds one websocket frame. Returns `Some(message)` once the buffered
    /// input ends with the sync-flush suffix. After an error the caller must
    /// reconnect with a new `ZlibStream`: the shared dictionary is invalid.
    pub fn push(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, ZlibError> {
        self.push_at(frame, Instant::now())
    }

    pub fn push_at(&mut self, frame: &[u8], now: Instant) -> Result<Option<Vec<u8>>, ZlibError> {
        self.check_frame_timeout(now)?;
        if frame.len() > MAX_COMPRESSED - self.input.len() {
            return Err(self.invalidate(ZlibError::TooLarge));
        }
        // Nearly always one frame is one message: nothing to join.
        if self.input.is_empty() && frame.ends_with(&SUFFIX) {
            self.frame_deadline = None;
            return self.finish(frame).map(Some);
        }
        let needed = self.input.len() + frame.len();
        if needed > self.input.capacity() {
            let target = needed.next_power_of_two().max(OUT_INITIAL);
            self.input
                .try_reserve_exact(target - self.input.len())
                .map_err(|_| self.invalidate(ZlibError::TooLarge))?;
        }
        self.input.extend_from_slice(frame);
        if !self.input.ends_with(&SUFFIX) {
            // Only the first fragment starts the timer. A trickle cannot extend it.
            self.frame_deadline
                .get_or_insert_with(|| now + FRAME_TIMEOUT);
            return Ok(None);
        }

        self.frame_deadline = None;
        let input = std::mem::take(&mut self.input);
        self.finish(&input).map(Some)
    }

    /// Inflates a whole message; the caller owns the result and nothing of
    /// it stays here.
    fn finish(&mut self, input: &[u8]) -> Result<Vec<u8>, ZlibError> {
        match self.inflate(input) {
            Ok(()) => Ok(std::mem::take(&mut self.output)),
            Err(error) => Err(self.invalidate(error)),
        }
    }

    fn invalidate(&mut self, error: ZlibError) -> ZlibError {
        self.failure = Some(error.clone());
        self.frame_deadline = None;
        self.input = Vec::new();
        self.output = Vec::new();
        error
    }

    fn inflate(&mut self, input: &[u8]) -> Result<(), ZlibError> {
        let mut consumed = 0usize;
        // Bytes of this message already handed to `split`.
        let mut passed = 0usize;
        let mut split: Option<ReadySplit> = None;
        self.guilds = Vec::new();
        loop {
            if split.is_none() && self.output.len() >= WINDOW {
                split = ReadySplit::new(&self.output);
            }
            if let Some(split) = &mut split
                && self.output.len() == self.output.capacity()
            {
                split.feed(&self.output);
                passed += self.output.len();
                self.output.clear();
            }
            if self.output.capacity() == self.output.len() {
                // Leave one probe byte in the final allocation to distinguish
                // exactly MAX_DECOMPRESSED from a stream with pending output.
                let target = (self.output.len() * 2).max(OUT_INITIAL);
                let target = if target >= MAX_DECOMPRESSED {
                    MAX_DECOMPRESSED + 1
                } else {
                    target
                };
                self.output
                    .try_reserve_exact(target - self.output.len())
                    .map_err(|_| ZlibError::TooLarge)?;
            }
            let before_in = self.inflater.total_in();
            let before_out = self.output.len();
            let status = self.inflater.decompress_vec(
                &input[consumed..],
                &mut self.output,
                FlushDecompress::Sync,
            );
            if passed + self.output.len() > MAX_DECOMPRESSED {
                return Err(ZlibError::TooLarge);
            }
            let status = status.map_err(ZlibError::Decompress)?;
            let read = (self.inflater.total_in() - before_in) as usize;
            consumed += read;
            if consumed == input.len()
                && (status == Status::StreamEnd || self.output.len() < self.output.capacity())
            {
                if let Some(mut split) = split {
                    split.feed(&self.output);
                    (self.output, self.guilds) = split.finish();
                }
                return Ok(());
            }
            if status == Status::StreamEnd || (read == 0 && self.output.len() == before_out) {
                return Err(ZlibError::Incomplete);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    fn compress(c: &mut Compress, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 64);
        c.compress_vec(data, &mut out, FlushCompress::Sync).unwrap();
        assert!(out.ends_with(&SUFFIX));
        out
    }

    /// A READY larger than the window: the guilds come out converted and
    /// the rest of the JSON whole; the next message is untouched.
    #[test]
    fn large_ready_is_split() {
        let guild = |n: u64| {
            let channels: Vec<_> = (0..300)
                .map(|c| {
                    format!(
                        r#"{{"id":"{}","type":0,"name":"canal-{c}","topic":"{}"}}"#,
                        n * 1000 + c,
                        "x".repeat(90)
                    )
                })
                .collect();
            format!(
                r#"{{"id":"{n}","name":"s{n}","channels":[{}]}}"#,
                channels.join(",")
            )
        };
        let guilds: Vec<_> = (1..=9).map(guild).collect();
        let json = format!(
            r#"{{"t":"READY","s":1,"op":0,"d":{{"v":9,"guilds":[{}],"user":{{"id":"5","username":"yo"}}}}}}"#,
            guilds.join(",")
        );
        assert!(json.len() > 4 * WINDOW);
        let mut c = Compress::new(Compression::default(), true);
        let mut z = ZlibStream::new();
        let rest = z.push(&compress(&mut c, json.as_bytes())).unwrap().unwrap();
        assert_eq!(
            std::str::from_utf8(&rest).unwrap(),
            r#"{"t":"READY","s":1,"op":0,"d":{"v":9,"guilds":[],"user":{"id":"5","username":"yo"}}}"#
        );
        let taken = z.take_guilds();
        assert_eq!(taken.len(), 9);
        assert!(
            taken
                .iter()
                .flatten()
                .all(|g| g.guild().channels.len() == 300)
        );
        assert_eq!(z.push(&compress(&mut c, JSON)).unwrap().unwrap(), JSON);
        assert!(z.take_guilds().is_empty());
    }

    const JSON: &[u8] = br#"{"op":10,"d":{"heartbeat_interval":41250}}"#;

    #[test]
    fn single_message() {
        let mut c = Compress::new(Compression::default(), true);
        let mut z = ZlibStream::new();
        assert_eq!(z.push(&compress(&mut c, JSON)).unwrap().unwrap(), JSON);
    }

    #[test]
    fn split_frames() {
        let mut c = Compress::new(Compression::default(), true);
        let data = compress(&mut c, JSON);
        let (a, rest) = data.split_at(5);
        let (b, d) = rest.split_at(5);
        let mut z = ZlibStream::new();
        assert!(z.push(a).unwrap().is_none());
        assert!(z.push(b).unwrap().is_none());
        assert_eq!(z.push(d).unwrap().unwrap(), JSON);
    }

    #[test]
    fn incomplete_frame_times_out_even_if_fragments_keep_arriving() {
        let mut c = Compress::new(Compression::default(), true);
        let data = compress(&mut c, JSON);
        let now = Instant::now();
        let deadline = now + Duration::from_secs(30);
        let mut z = ZlibStream::new();
        assert_eq!(z.frame_deadline(), None);
        assert!(z.push_at(&data[..1], now).unwrap().is_none());
        assert_eq!(z.frame_deadline(), Some(deadline));
        let before = deadline - Duration::from_millis(1);
        assert!(z.push_at(&data[1..5], before).unwrap().is_none());
        assert!(z.check_frame_timeout(before).is_ok());
        assert!(matches!(
            z.check_frame_timeout(deadline),
            Err(ZlibError::Timeout)
        ));
        assert!(z.input.is_empty());
        assert!(matches!(
            z.push_at(&data[5..], deadline),
            Err(ZlibError::Timeout)
        ));
    }

    #[test]
    fn completed_frame_clears_deadline_and_late_suffix_is_rejected() {
        let mut c = Compress::new(Compression::default(), true);
        let mut z = ZlibStream::new();
        let first = compress(&mut c, JSON);
        let next = compress(&mut c, JSON);
        let now = Instant::now();
        z.push_at(&first[..5], now).unwrap();
        let before = now + Duration::from_secs(29);
        assert_eq!(z.push_at(&first[5..], before).unwrap().unwrap(), JSON);
        assert_eq!(z.frame_deadline(), None);
        let later = now + Duration::from_secs(60);
        z.check_frame_timeout(later).unwrap();
        z.push_at(&next[..5], later).unwrap();
        assert!(matches!(
            z.push_at(&next[5..], later + Duration::from_secs(30)),
            Err(ZlibError::Timeout)
        ));
    }

    #[test]
    fn shared_context() {
        let mut c = Compress::new(Compression::default(), true);
        let mut z = ZlibStream::new();
        let m2: &[u8] = br#"{"op":0,"t":"READY","s":1,"d":{"v":9}}"#;
        assert_eq!(z.push(&compress(&mut c, JSON)).unwrap().unwrap(), JSON);
        assert_eq!(z.push(&compress(&mut c, m2)).unwrap().unwrap(), m2);
    }

    #[test]
    fn large_message() {
        let mut c = Compress::new(Compression::default(), true);
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut z = ZlibStream::new();
        assert_eq!(z.push(&compress(&mut c, &big)).unwrap().unwrap(), big);
    }

    #[test]
    fn rejects_input_without_suffix_over_limit() {
        let mut z = ZlibStream::new();
        let chunk = vec![0; 1 << 20];
        for _ in 0..8 {
            assert!(z.push(&chunk).unwrap().is_none());
        }
        assert!(matches!(z.push(&[0]), Err(ZlibError::TooLarge)));
        assert!(matches!(z.push(&[]), Err(ZlibError::TooLarge)));
    }

    fn compressed_zeros(c: &mut Compress, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 << 10);
        c.compress_vec(&vec![0; len], &mut out, FlushCompress::Sync)
            .unwrap();
        assert!(out.ends_with(&SUFFIX));
        out
    }

    #[test]
    fn rejects_decompression_bomb() {
        let mut c = Compress::new(Compression::default(), true);
        let mut z = ZlibStream::new();
        let data = compressed_zeros(&mut c, 20 << 20);
        assert!(matches!(z.push(&data), Err(ZlibError::TooLarge)));
        assert!(matches!(
            z.push(&compress(&mut c, JSON)),
            Err(ZlibError::TooLarge)
        ));
    }

    #[test]
    fn exact_output_limit_releases_large_buffer() {
        let mut c = Compress::new(Compression::default(), true);
        let mut z = ZlibStream::new();
        let data = compressed_zeros(&mut c, 16 << 20);
        let message = z.push(&data).unwrap().unwrap();
        assert_eq!(message.len(), 16 << 20);
        assert!(z.output.capacity() <= 64 << 10);
        assert_eq!(z.push(&compress(&mut c, JSON)).unwrap().unwrap(), JSON);
    }

    #[test]
    fn garbage_is_error() {
        let mut z = ZlibStream::new();
        let mut g = vec![0x13, 0x37, 0xAB, 0xCD, 0xEF, 0x99, 0x12];
        g.extend_from_slice(&SUFFIX);
        assert!(z.push(&g).is_err());
    }
}
