//! Connecting and logging in.

use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpStream;

use crate::buffer::{Input, Output, text};
use crate::capabilities::Capabilities;
use crate::config::Config;
use crate::crypto::{Answer, Challenge};
use crate::error::{Error, Result};
use crate::reply::{Asked, Reply, message};
use crate::request::{UTF8, call, function};
use crate::types;
use crate::wire::{Packet, Wire, packet};

const DRIVER: &str = concat!("oracle-rs-queria : ", env!("CARGO_PKG_VERSION"));

/// The version of the protocol of Oracle 12.1, which gave packets longer lengths.
const OLDEST: u16 = 315;
const NEWEST: u16 = 319;

async fn open(config: &Config, host: &str, port: u16) -> Result<Wire> {
    let stream = TcpStream::connect((host, port)).await?;
    stream.set_nodelay(true)?;
    // A server that vanished while it worked on something would be waited for without end.
    let alive = TcpKeepalive::new().with_time(Duration::from_secs(60));
    SockRef::from(&stream).set_tcp_keepalive(&alive)?;
    encrypt(config, stream).await
}

async fn encrypt(config: &Config, stream: TcpStream) -> Result<Wire> {
    #[cfg(feature = "tls")]
    if let Some(tls) = &config.tls {
        let stream = tls.connect(stream, &config.host).await?;
        return Ok(Wire::new(Box::new(stream)));
    }
    let _ = config;
    Ok(Wire::new(Box::new(stream)))
}

/// The first packet. A long descriptor follows in one of its own.
fn connect_packet(config: &Config, descriptor: &str) -> Vec<u8> {
    /// Where the descriptor starts.
    const START: u16 = 74;
    /// Security may be negotiated again, and nothing else about it.
    const FLAGS: u8 = 0x80 | 0x04;
    let mut out = Output::default();
    out.u16(NEWEST);
    out.u16(300);
    out.u16(1);
    let size = config.packet_size.min(65_535) as u16;
    out.u16(size);
    out.u16(65_535);
    out.u16(0x4f98);
    out.u16(0);
    out.u16(1);
    out.u16(descriptor.len() as u16);
    out.u16(START);
    out.u32(0);
    out.raw(&[FLAGS, FLAGS]);
    out.zeros(24);
    out.u32(config.packet_size);
    out.u32(65_535);
    out.zeros(8);
    out.0
}

/// Finds the server, which may be somewhere else than the one that was asked.
async fn find(config: &Config) -> Result<Wire> {
    let mut wire = open(config, &config.host, config.port).await?;
    let mut descriptor = config.descriptor();
    // A few redirects are normal in a cluster.
    for _ in 0..10 {
        let answer;
        (wire, answer) = ask(wire, config, &descriptor).await?;
        let Packet { kind, payload, .. } = answer;
        let mut input = Input::new(payload);
        match kind {
            packet::ACCEPT => {
                wire.accepted(true, accepted(&mut input)?);
                return Ok(wire);
            }
            packet::REFUSE => return Err(refused(&mut input)?),
            packet::REDIRECT => {
                let length = usize::from(input.u16()?);
                if input.left() < length {
                    // It follows in a packet of its own.
                    input = Input::new(wire.receive_packet().await?.payload);
                    input.skip(2)?;
                }
                let data = text(input.take(length)?.to_vec())?;
                let (address, next) = data.split_once('\0').unwrap_or((&data, &descriptor));
                let host = value_of(address, "HOST");
                let port = value_of(address, "PORT").and_then(|port| port.parse().ok());
                let (Some(host), Some(port)) = (host, port) else {
                    return Err(Error::Protocol(format!("a redirect to {address}")));
                };
                wire = open(config, host, port).await?;
                descriptor = next.to_owned();
            }
            other => return Err(Error::Protocol(format!("a packet of type {other}"))),
        }
    }
    Err(Error::Protocol("too many redirects".to_owned()))
}

/// Reads how large packets may be, if this driver can go on.
pub fn accepted(input: &mut Input) -> Result<usize> {
    let version = input.u16()?;
    if version < OLDEST {
        let message = "the server is older than Oracle 12.1".to_owned();
        return Err(Error::Refused { code: None, message });
    }
    input.skip(12)?;
    if input.u8()? & 0x10 != 0 {
        let message = "the server insists on Oracle's own encryption, which this driver doesn't \
                       have; TLS works";
        return Err(Error::Refused { code: Some(12660), message: message.to_owned() });
    }
    input.skip(9)?;
    Ok(input.u32()? as usize)
}

/// Reads why the server refused the connection.
pub fn refused(input: &mut Input) -> Result<Error> {
    input.skip(2)?;
    let length = input.u16()?;
    let message = String::from_utf8_lossy(input.take(length.into())?).into_owned();
    let code = value_of(&message, "ERR").and_then(|code| code.parse().ok());
    Ok(Error::Refused { code, message: explain(code, message) })
}

async fn ask(mut wire: Wire, config: &Config, descriptor: &str) -> Result<(Wire, Packet)> {
    /// Another process of the server took over, and doesn't know the keys.
    const ENCRYPT_ANEW: u8 = 0x8;
    /// The longest descriptor that fits in the first packet.
    const SHORT: usize = 230;
    let mut first = connect_packet(config, descriptor);
    let separate = descriptor.len() > SHORT;
    if !separate {
        first.extend_from_slice(descriptor.as_bytes());
    }
    loop {
        wire.send_packet(packet::CONNECT, &first).await?;
        if separate {
            wire.send(descriptor.as_bytes()).await?;
        }
        let answer = wire.receive_packet().await?;
        if answer.kind != packet::RESEND {
            return Ok((wire, answer));
        }
        if answer.flags & ENCRYPT_ANEW != 0 {
            // Nothing is on its way, as the server waits.
            wire = encrypt(config, wire.into_tcp()).await?;
        }
    }
}

/// The value in `(NAME=value)`.
fn value_of<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let start = text.find(&format!("({name}="))? + name.len() + 2;
    text[start..].split(')').next()
}

fn explain(code: Option<u32>, message: String) -> String {
    let what = match code {
        Some(12514 | 12504 | 12518 | 12521) => "the listener doesn't know this service",
        Some(12505) => "the listener doesn't know this SID",
        Some(12516 | 12519 | 12520) => "no more connections fit",
        Some(12526..=12528) => "the database is starting or being stopped",
        _ => return message,
    };
    format!("{what}: ORA-{:05}", code.unwrap_or_default())
}

/// Reads what the server says about itself.
pub fn protocol(input: &mut Input) -> Result<Capabilities> {
    if input.u8()? != message::PROTOCOL {
        return Err(Error::Protocol("no answer about the protocol".to_owned()));
    }
    input.skip(2)?;
    while input.u8()? != 0 {
        // Its name for the system it runs on.
    }
    input.skip(3)?;
    let count = input.u16_le()?;
    input.skip(usize::from(count) * 5)?;
    let length = input.u16()?;
    let sets = input.take(length.into())?;
    let at = |i: usize| sets.get(i).copied().unwrap_or_default();
    let place = 6 + usize::from(at(5)) + usize::from(at(6)) + 3;
    let national = u16::from_be_bytes([at(place), at(place + 1)]);
    let compile_time = input.bytes()?.unwrap_or_default();
    input.bytes()?;
    Ok(Capabilities::new(&compile_time, national))
}

/// Reads which types the server knows, which says nothing new.
pub fn data_types(input: &mut Input) -> Result<()> {
    if input.u8()? != message::DATA_TYPES {
        return Err(Error::Protocol("no answer about data types".to_owned()));
    }
    while input.u16()? != 0 {
        if input.u16()? != 0 {
            input.skip(4)?;
        }
    }
    Ok(())
}

/// Agrees on what both sides can do.
async fn negotiate(wire: &mut Wire) -> Result<Capabilities> {
    let mut out = Output::default();
    out.raw(&[message::PROTOCOL, 6, 0]);
    out.raw(DRIVER.as_bytes());
    out.u8(0);
    wire.send(&out.0).await?;
    let mut found = None;
    wire.receive(&mut |input: &mut Input| -> Result<()> {
        found = Some(protocol(input)?);
        Ok(())
    })
    .await?;
    let caps = found.ok_or_else(|| Error::Protocol("no capabilities".to_owned()))?;

    let mut out = Output::default();
    out.u8(message::DATA_TYPES);
    out.u16_le(UTF8 as u16);
    out.u16_le(UTF8 as u16);
    // Characters have several bytes, and lengths may be converted.
    out.u8(1 | 2);
    out.bytes(&caps.compile_time());
    out.bytes(&Capabilities::RUN_TIME);
    types::write(&mut out);
    wire.send(&out.0).await?;
    wire.receive(&mut data_types).await?;
    Ok(caps)
}

/// Oracle folds the names of users to upper case, unless they are in quotes.
fn user(name: &str) -> String {
    match name.strip_prefix('"').and_then(|name| name.strip_suffix('"')) {
        Some(exact) => exact.to_owned(),
        None => name.to_uppercase(),
    }
}

/// Sends one of the two messages for logging in. Returns the names and values of the answer.
async fn log_in_step(
    wire: &mut Wire,
    caps: Capabilities,
    code: u8,
    user: &str,
    pairs: &[(&str, &str, u32)],
) -> Result<Vec<(String, String, u32)>> {
    const LOG_ON: u32 = 0x1;
    const WITH_PASSWORD: u32 = 0x100;
    let last = code == function::LOG_IN;
    let mut out = Output::default();
    call(&mut out, &caps, code, if last { 2 } else { 1 });
    out.pointer(user.len());
    out.number(if last { LOG_ON | WITH_PASSWORD } else { LOG_ON });
    out.pointer(pairs.len());
    out.raw(&[1, 1]);
    out.bytes(user.as_bytes());
    pairs.iter().for_each(|(name, value, flag)| out.pair(name, value, *flag));
    wire.send(&out.0).await?;
    let mut reply = Reply::new(caps, Asked::LogIn, [].into());
    wire.receive(&mut reply).await?;
    match reply.end.error {
        Some(e) => Err(Error::Oracle(e)),
        None => Ok(reply.pairs),
    }
}

async fn log_in(wire: &mut Wire, caps: Capabilities, config: &Config) -> Result<()> {
    let user = user(&config.username);
    if user.is_empty() {
        return Err(Error::Config("the connection needs a user".to_owned()));
    }
    let variable = |names: &[&str]| {
        let found = names.iter().find_map(|name| std::env::var(name).ok());
        found.unwrap_or_else(|| "unknown".to_owned())
    };
    let program = std::env::current_exe().ok();
    let program = program.as_ref().and_then(|path| path.file_name()?.to_str());
    let first = log_in_step(
        wire,
        caps,
        function::LOG_IN_START,
        &user,
        &[
            ("AUTH_TERMINAL", "unknown", 0),
            ("AUTH_PROGRAM_NM", program.unwrap_or("unknown"), 0),
            ("AUTH_MACHINE", &variable(&["HOSTNAME", "COMPUTERNAME"]), 0),
            ("AUTH_PID", &std::process::id().to_string(), 0),
            ("AUTH_SID", &variable(&["USER", "USERNAME"]), 0),
        ],
    )
    .await?;
    let mut challenge = Challenge::default();
    for (name, value, flag) in first {
        match &*name {
            "AUTH_SESSKEY" => challenge.session_key = value,
            "AUTH_VFR_DATA" => (challenge.verifier, challenge.verifier_type) = (value, flag),
            "AUTH_PBKDF2_CSK_SALT" => challenge.salt = value,
            "AUTH_PBKDF2_VGEN_COUNT" => {
                challenge.password_iterations = value.parse().unwrap_or_default();
            }
            "AUTH_PBKDF2_SDER_COUNT" => {
                challenge.key_iterations = value.parse().unwrap_or_default();
            }
            _ => {}
        }
    }
    // Deriving the keys takes a few milliseconds of computing.
    let password = config.password.clone().into_bytes();
    let answer = tokio::task::spawn_blocking(move || Answer::new(&challenge, &password));
    let answer = answer.await.map_err(|e| Error::Authentication(e.to_string()))??;
    let charset = UTF8.to_string();
    let session: Vec<_> =
        config.session.iter().map(|(k, v)| format!("{k}='{}'", v.replace('\'', "''"))).collect();
    let session = format!("ALTER SESSION SET {}\0", session.join(" "));
    let mut pairs = vec![("AUTH_SESSKEY", &*answer.session_key, 1)];
    if let Some(key) = &answer.speedy_key {
        pairs.push(("AUTH_PBKDF2_SPEEDY_KEY", key, 0));
    }
    pairs.extend([
        ("AUTH_PASSWORD", &*answer.password, 0),
        ("SESSION_CLIENT_CHARSET", &charset, 0),
        ("SESSION_CLIENT_DRIVER_NAME", DRIVER, 0),
        ("SESSION_CLIENT_VERSION", "54530048", 0),
    ]);
    if !config.session.is_empty() {
        pairs.push(("AUTH_ALTER_SESSION", &session, 1));
    }
    let last = log_in_step(wire, caps, function::LOG_IN, &user, &pairs).await?;
    let response = last.iter().find(|(name, ..)| name == "AUTH_SVR_RESPONSE");
    // Without it, this may be anybody who wants to be told what the program saves.
    answer.check(response.map_or("", |(_, response, _)| response))
}

pub async fn connect(config: &Config) -> Result<(Wire, Capabilities)> {
    let work = async {
        let mut wire = find(config).await?;
        let caps = negotiate(&mut wire).await?;
        log_in(&mut wire, caps, config).await?;
        Ok((wire, caps))
    };
    tokio::time::timeout(config.connect_timeout, work).await.map_err(|_| Error::Timeout)?
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    /// Answers the two messages of a login with these names and values.
    async fn answer(listener: TcpListener, answers: [Vec<(&'static str, String, u32)>; 2]) {
        let (stream, _) = listener.accept().await.unwrap();
        let mut wire = Wire::new(Box::new(stream));
        for pairs in answers {
            wire.receive_packet().await.unwrap();
            let mut out = Output::default();
            out.u8(message::PARAMETER);
            out.size(pairs.len());
            pairs.iter().for_each(|(name, value, flag)| out.pair(name, value, *flag));
            out.u8(message::STATUS);
            out.zeros(2);
            wire.send(&out.0).await.unwrap();
        }
    }

    /// Whoever answers has to know the password too.
    #[tokio::test]
    async fn servers_that_prove_nothing() {
        let config = Config::new("127.0.0.1", 1, "x", "scott", "tiger");
        for proof in [None, Some(String::new()), Some("00".repeat(48)), Some("nothing".into())] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let stream = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            let first = vec![
                ("AUTH_SESSKEY", "5A".repeat(48), 0),
                ("AUTH_VFR_DATA", "00112233445566778899".to_owned(), 0x1b25),
            ];
            let last = proof.clone().map(|proof| ("AUTH_SVR_RESPONSE", proof, 0));
            let server = tokio::spawn(answer(listener, [first, last.into_iter().collect()]));
            let mut wire = Wire::new(Box::new(stream));
            let result = log_in(&mut wire, Capabilities::new(&[], 0), &config).await;
            assert!(matches!(result, Err(Error::Authentication(_))), "{proof:?}: {result:?}");
            server.await.unwrap();
        }
    }
}
