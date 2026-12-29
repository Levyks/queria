//! Packets, and the messages in them.

use std::pin::Pin;
use std::task::{Context, Waker};

use tokio::io::{
    AsyncBufRead as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::net::TcpStream;

use crate::buffer::Input;
use crate::error::{Error, Result};

const HEADER: usize = 8;
/// Longer packets don't exist.
const LONGEST: usize = 2_097_152;

pub mod packet {
    pub const CONNECT: u8 = 1;
    pub const ACCEPT: u8 = 2;
    pub const REFUSE: u8 = 4;
    pub const REDIRECT: u8 = 5;
    pub const DATA: u8 = 6;
    pub const RESEND: u8 = 11;
    pub const MARKER: u8 = 12;
    pub const CONTROL: u8 = 14;
}

/// What a marker packet says.
#[derive(Clone, Copy, PartialEq)]
enum Marker {
    /// Stop what you are doing.
    Break = 1,
    /// Forget it, and go on with the next message.
    Reset = 2,
}

impl Marker {
    fn is_in(self, payload: &[u8]) -> bool {
        payload.get(2) == Some(&(self as u8))
    }
}

/// Set in a packet of data when the connection ends.
const END_OF_FILE: u16 = 0x40;

pub trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin {
    /// Without its encryption, if it has any.
    fn into_tcp(self: Box<Self>) -> TcpStream;
}
impl Stream for TcpStream {
    fn into_tcp(self: Box<Self>) -> TcpStream {
        *self
    }
}

/// What makes sense of a response. The parts may arrive in any number of packets.
pub trait Response: Send {
    /// Reads as much as possible, marking what it used. Fails with [`Error::Incomplete`]
    /// until the last part was read.
    fn read(&mut self, input: &mut Input) -> Result<()>;

    /// The server gave up in the middle, and starts a new response that says why.
    fn restart(&mut self) {}
}

impl<F: FnMut(&mut Input) -> Result<()> + Send> Response for F {
    fn read(&mut self, input: &mut Input) -> Result<()> {
        self(input)
    }
}

pub struct Packet {
    pub kind: u8,
    pub flags: u8,
    pub payload: Vec<u8>,
}

pub struct Wire {
    stream: BufReader<Box<dyn Stream>>,
    /// The length in a packet's header has four bytes instead of two.
    long_lengths: bool,
    /// The largest packet.
    size: usize,
    /// What arrived of the next packet. It stays here if nobody waits for the rest any more.
    partial: Vec<u8>,
    /// This side said that it forgets the rest, and the server hasn't yet.
    resetting: bool,
}

impl Wire {
    pub fn new(stream: Box<dyn Stream>) -> Self {
        Wire {
            stream: BufReader::new(stream),
            long_lengths: false,
            size: 8192,
            partial: Vec::new(),
            resetting: false,
        }
    }

    /// Whether the server closed the connection, or said something without being asked, which it
    /// does when it is about to.
    pub fn is_stale(&mut self) -> bool {
        let mut context = Context::from_waker(Waker::noop());
        Pin::new(&mut self.stream).poll_fill_buf(&mut context).is_ready()
    }

    /// The connection underneath, for encrypting it anew.
    pub fn into_tcp(self) -> TcpStream {
        self.stream.into_inner().into_tcp()
    }

    /// What both sides agreed on.
    pub fn accepted(&mut self, long_lengths: bool, size: usize) {
        self.long_lengths = long_lengths;
        self.size = size.clamp(512, LONGEST);
    }

    fn header(&self, out: &mut Vec<u8>, kind: u8, length: usize) {
        let length = (HEADER + length) as u32;
        if self.long_lengths {
            out.extend_from_slice(&length.to_be_bytes());
        } else {
            out.extend_from_slice(&(length as u16).to_be_bytes());
            out.extend_from_slice(&[0, 0]);
        }
        out.extend_from_slice(&[kind, 0, 0, 0]);
    }

    pub async fn send_packet(&mut self, kind: u8, payload: &[u8]) -> Result<()> {
        let mut out = Vec::with_capacity(HEADER + payload.len());
        self.header(&mut out, kind, payload.len());
        out.extend_from_slice(payload);
        self.stream.write_all(&out).await?;
        Ok(self.stream.flush().await?)
    }

    async fn send_marker(&mut self, marker: Marker) -> Result<()> {
        self.send_packet(packet::MARKER, &[1, 0, marker as u8]).await
    }

    async fn send_reset(&mut self) -> Result<()> {
        self.resetting = true;
        self.send_marker(Marker::Reset).await
    }

    /// Asks the server to stop what it is doing.
    pub async fn send_break(&mut self) -> Result<()> {
        self.send_marker(Marker::Break).await
    }

    /// Sends a message in as many packets as it needs.
    pub async fn send(&mut self, message: &[u8]) -> Result<()> {
        const FLAGS: usize = 2;
        let most = self.size - HEADER - FLAGS;
        let packets = message.len().div_ceil(most);
        let mut out = Vec::with_capacity(message.len() + packets * (HEADER + FLAGS));
        for part in message.chunks(most) {
            self.header(&mut out, packet::DATA, FLAGS + part.len());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(part);
        }
        self.stream.write_all(&out).await?;
        Ok(self.stream.flush().await?)
    }

    pub async fn receive_packet(&mut self) -> Result<Packet> {
        self.fill(HEADER).await?;
        let [a, b, c, d, kind, flags, ..] = self.partial[..] else { return Err(Error::Closed) };
        let length = if self.long_lengths {
            u32::from_be_bytes([a, b, c, d]) as usize
        } else {
            u16::from_be_bytes([a, b]).into()
        };
        if !(HEADER..=LONGEST).contains(&length) {
            return Err(Error::Protocol(format!("a packet of {length} bytes")));
        }
        self.fill(length).await?;
        let payload = self.partial.split_off(HEADER);
        self.partial.clear();
        Ok(Packet { kind, flags, payload })
    }

    /// Reads until this much of a packet is there.
    async fn fill(&mut self, length: usize) -> Result<()> {
        while self.partial.len() < length {
            let missing = length - self.partial.len();
            self.partial.reserve(missing);
            let mut rest = (&mut self.stream).take(missing as u64);
            if rest.read_buf(&mut self.partial).await? == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
            }
        }
        Ok(())
    }

    /// Reads one whole response.
    pub async fn receive(&mut self, response: &mut impl Response) -> Result<()> {
        let mut input = Input::default();
        loop {
            let Packet { mut kind, mut payload, .. } = self.receive_packet().await?;
            if kind == packet::MARKER {
                payload = self.reset().await?;
                kind = packet::DATA;
                input = Input::default();
                response.restart();
            }
            match kind {
                packet::DATA => {}
                // News about the server, such as that it will shut down.
                packet::CONTROL => continue,
                other => return Err(Error::Protocol(format!("a packet of type {other}"))),
            }
            let (flags, data) = payload
                .split_at_checked(2)
                .ok_or_else(|| Error::Protocol("a packet without flags".to_owned()))?;
            if data.is_empty() && flags[1] & END_OF_FILE as u8 != 0 {
                return Err(Error::Closed);
            }
            input.extend(data);
            match response.read(&mut input) {
                Err(Error::Incomplete) => input.back(),
                Ok(()) if input.left() > 0 => {
                    let message = format!("{} bytes after the end", input.left());
                    return Err(Error::Protocol(message));
                }
                result => return result,
            }
        }
    }

    /// Asks the server to stop a call whose answer may have arrived in part, and reads what it
    /// says instead. It says something even if it had finished by then.
    pub async fn stop(&mut self, response: &mut impl Response) -> Result<()> {
        self.send_break().await?;
        let mut input = Input::default();
        // Whether data is about that, and not the rest of the earlier answer.
        let mut stopped = false;
        loop {
            let Packet { kind, payload, .. } = self.receive_packet().await?;
            match kind {
                packet::MARKER if Marker::Reset.is_in(&payload) && self.resetting => {
                    self.resetting = false;
                }
                packet::MARKER => {
                    // The server's answer. Or it stopped because of a mistake at the same moment,
                    // and then it only tells that one.
                    let crossed = Marker::Break.is_in(&payload);
                    self.send_reset().await?;
                    self.resetting = crossed;
                    stopped = true;
                    input = Input::default();
                    response.restart();
                }
                packet::DATA if stopped => {
                    input.extend(payload.get(2..).unwrap_or_default());
                    match response.read(&mut input) {
                        Err(Error::Incomplete) => input.back(),
                        result => return result,
                    }
                }
                packet::DATA | packet::CONTROL => {}
                other => return Err(Error::Protocol(format!("a packet of type {other}"))),
            }
        }
    }

    /// After a marker, both sides say that they forget the rest. Returns the first packet of
    /// what the server has to say instead.
    async fn reset(&mut self) -> Result<Vec<u8>> {
        loop {
            self.send_reset().await?;
            while self.resetting {
                let Packet { kind, payload, .. } = self.receive_packet().await?;
                self.resetting = kind != packet::MARKER || !Marker::Reset.is_in(&payload);
            }
            loop {
                let Packet { kind, payload, .. } = self.receive_packet().await?;
                if kind == packet::DATA {
                    return Ok(payload);
                }
                // Another row of a batch went wrong, and this has to be answered too. Some
                // servers send the other marker several times, which means nothing.
                if kind == packet::MARKER && Marker::Break.is_in(&payload) {
                    break;
                }
            }
        }
    }

    /// Tells the server that nothing follows, and closes the connection.
    pub async fn shut_down(mut self) {
        let _ = self.send_packet(packet::DATA, &END_OF_FILE.to_be_bytes()).await;
        let _ = self.stream.shutdown().await;
    }
}
