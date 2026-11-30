//! A minimal, **read-only** IMAP client (ADR 0035 §2–3): just enough IMAP4rev1 to copy new messages out of a
//! mailbox without ever changing it.
//!
//! The command set is closed: `LOGIN`, `EXAMINE` (the read-only select, RFC 3501 §6.3.2), `UID FETCH` with
//! `(UID)` or `BODY.PEEK[]` attributes, and `LOGOUT`. [`Client::command`] refuses anything else before a byte
//! leaves the process — never `SELECT`, `STORE`, `COPY`, `MOVE`, `EXPUNGE`, `APPEND`, and never a non-PEEK
//! `BODY[]` fetch (which would set `\Seen`). `EXAMINE` must come back `[READ-ONLY]`, else the session aborts.
//!
//! Hand-rolled instead of the `imap` crate: its `rustls-tls` feature links rustls 0.22 beside the workspace's 0.23.
//! TLS here = rustls 0.23 + ring + the webpki roots ureq/reqwest already use.
//!
//! The password is never logged or put into an error: [`Client::login`] scrubs it from every message.

use anyhow::{Result, anyhow, bail};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

/// Commands this client may send (the verb; `UID FETCH` is two words).
pub const ALLOWED: &[&str] = &["LOGIN", "EXAMINE", "UID FETCH", "LOGOUT", "CAPABILITY", "NOOP"];

/// Check one command line (without tag) against the read-only rules. `Err` = it would write to the mailbox.
pub fn check_command(cmd: &str) -> Result<()> {
    let up = cmd.trim_start().to_ascii_uppercase();
    let verb = ALLOWED.iter().find(|v| up == **v || up.starts_with(&format!("{v} ")));
    let Some(verb) = verb else { bail!("imap: command refused (read-only client): {}", up.split_whitespace().take(2).collect::<Vec<_>>().join(" ")) };
    if *verb == "UID FETCH" {
        // a plain BODY[...] fetch sets \Seen; only BODY.PEEK[...] is allowed. RFC822 / RFC822.TEXT set \Seen too.
        let rest = up.replace("BODY.PEEK[", "");
        let body_no_peek = rest.contains("BODY[") || rest.contains("BINARY[");
        if body_no_peek || rest.contains("RFC822 ") || rest.contains("RFC822)") || rest.contains("RFC822.TEXT") || rest.contains("RFC822.HEADER") {
            bail!("imap: fetch refused — only BODY.PEEK[] may fetch content (a BODY[]/RFC822 fetch sets \\Seen)");
        }
    }
    Ok(())
}

/// One untagged response line with its literals (`{n}` blocks) in order.
#[derive(Debug, Default, Clone)]
pub struct Untagged {
    /// The text with every literal replaced by `{n}`.
    pub text: String,
    pub literals: Vec<Vec<u8>>,
}

/// The status of `EXAMINE`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Examined {
    pub exists: u64,
    pub uidvalidity: u64,
    pub uidnext: Option<u64>,
}

/// One fetched message.
#[derive(Debug, Clone, Default)]
pub struct Fetched {
    pub uid: u64,
    pub flags: Vec<String>,
    pub internal_date: Option<String>,
    pub size: Option<u64>,
    pub raw: Vec<u8>,
}

pub struct Client<S: Read + Write> {
    stream: S,
    buf: Vec<u8>,
    tag: u32,
    secret: Option<String>,
    /// Every command line sent (tag stripped, LOGIN arguments masked) — the test's proof of what went out.
    pub sent: Vec<String>,
}

pub type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// Open a TLS connection (`imaps`, implicit TLS) and read the greeting.
pub fn connect(host: &str, port: u16) -> Result<Client<TlsStream>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| anyhow!("imap: bad host {host}: {e}"))?;
    let conn = rustls::ClientConnection::new(Arc::new(cfg), name)?;
    let addr = (host, port).to_socket_addrs()?.next().ok_or_else(|| anyhow!("imap: {host} does not resolve"))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(20))?;
    tcp.set_read_timeout(Some(Duration::from_secs(90)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(60)))?;
    Client::new(rustls::StreamOwned::new(conn, tcp))
}

/// Quote an IMAP string (RFC 3501 quoted): `"` and `\` escaped. `None` = needs a literal (CR/LF/NUL/8-bit).
fn quote(s: &str) -> Option<String> {
    if s.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0 || b >= 0x80) {
        return None;
    }
    Some(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

impl<S: Read + Write> Client<S> {
    /// Wrap a connected stream and read the server greeting (`* OK …`).
    pub fn new(stream: S) -> Result<Client<S>> {
        let mut c = Client { stream, buf: Vec::new(), tag: 0, secret: None, sent: Vec::new() };
        let g = c.read_line()?;
        let gs = String::from_utf8_lossy(&g);
        if !gs.starts_with("* OK") && !gs.starts_with("* PREAUTH") {
            bail!("imap: unexpected greeting: {}", gs.trim_end());
        }
        Ok(c)
    }

    fn scrub(&self, s: &str) -> String {
        match &self.secret {
            Some(p) if !p.is_empty() => s.replace(p.as_str(), "***"),
            _ => s.to_string(),
        }
    }

    fn fill(&mut self) -> Result<()> {
        let mut tmp = [0u8; 16384];
        let n = self.stream.read(&mut tmp)?;
        if n == 0 {
            bail!("imap: connection closed by server");
        }
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }

    /// One line including CRLF.
    fn read_line(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                let line: Vec<u8> = self.buf.drain(..i + 2).collect();
                return Ok(line);
            }
            if self.buf.len() > 64 * 1024 * 1024 {
                bail!("imap: response line too long");
            }
            self.fill()?;
        }
    }

    fn read_exact_n(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.buf.len() < n {
            self.fill()?;
        }
        Ok(self.buf.drain(..n).collect())
    }

    /// One logical response line: text + its literals.
    fn read_logical(&mut self) -> Result<Untagged> {
        let mut u = Untagged::default();
        loop {
            let line = self.read_line()?;
            let s = String::from_utf8_lossy(&line[..line.len() - 2]).into_owned();
            // a literal announcement `{n}` (or `{n+}`) at the end of the line
            let lit = s.strip_suffix('}').and_then(|t| t.rfind('{').map(|i| (i, t[i + 1..].trim_end_matches('+').parse::<usize>().ok())));
            if let Some((_, Some(n))) = lit {
                u.text.push_str(&s);
                let bytes = self.read_exact_n(n)?;
                u.literals.push(bytes);
                continue;
            }
            u.text.push_str(&s);
            return Ok(u);
        }
    }

    /// Send one command (checked against [`ALLOWED`]) and collect the untagged responses up to its tagged OK.
    pub fn command(&mut self, cmd: &str) -> Result<(Vec<Untagged>, String)> {
        check_command(cmd)?;
        self.tag += 1;
        let tag = format!("m{}", self.tag);
        let shown = if cmd.to_ascii_uppercase().starts_with("LOGIN ") { "LOGIN ***".to_string() } else { cmd.to_string() };
        self.sent.push(shown);
        self.stream.write_all(format!("{tag} {cmd}\r\n").as_bytes())?;
        self.stream.flush()?;
        let mut out = Vec::new();
        loop {
            let u = self.read_logical()?;
            if let Some(rest) = u.text.strip_prefix(&format!("{tag} ")) {
                let rest = rest.to_string();
                if rest.starts_with("OK") {
                    return Ok((out, rest));
                }
                let verb = cmd.split_whitespace().next().unwrap_or("");
                bail!("imap: {verb} failed: {}", self.scrub(&rest));
            }
            if u.text.starts_with('+') {
                bail!("imap: unexpected continuation request");
            }
            out.push(u);
        }
    }

    /// `LOGIN user pass`. The password is masked in [`Client::sent`] and scrubbed from errors.
    pub fn login(&mut self, user: &str, pass: &str) -> Result<()> {
        self.secret = Some(pass.to_string());
        let (u, p) = (quote(user).ok_or_else(|| anyhow!("imap: user name needs a literal (unsupported)"))?, quote(pass).ok_or_else(|| anyhow!("imap: password has characters this client cannot quote (CR/LF/8-bit)"))?);
        self.command(&format!("LOGIN {u} {p}")).map(|_| ()).map_err(|e| anyhow!(self.scrub(&e.to_string())))
    }

    /// `EXAMINE <mailbox>` — must answer `[READ-ONLY]`.
    pub fn examine(&mut self, mailbox: &str) -> Result<Examined> {
        let q = quote(mailbox).ok_or_else(|| anyhow!("imap: mailbox name needs a literal (unsupported)"))?;
        let (lines, ok) = self.command(&format!("EXAMINE {q}"))?;
        if !ok.to_ascii_uppercase().contains("[READ-ONLY]") {
            bail!("imap: EXAMINE {mailbox} did not answer [READ-ONLY] ({}) — aborting so nothing can change", ok.trim());
        }
        let mut e = Examined::default();
        for l in &lines {
            let t = l.text.to_ascii_uppercase();
            if let Some(n) = t.strip_prefix("* ").and_then(|r| r.strip_suffix(" EXISTS")) {
                e.exists = n.trim().parse().unwrap_or(0);
            }
            if let Some(v) = num_after(&t, "[UIDVALIDITY ") {
                e.uidvalidity = v;
            }
            if let Some(v) = num_after(&t, "[UIDNEXT ") {
                e.uidnext = Some(v);
            }
        }
        if e.uidvalidity == 0 {
            bail!("imap: EXAMINE {mailbox} returned no UIDVALIDITY");
        }
        Ok(e)
    }

    /// Every UID ≥ `from` (`UID FETCH from:* (UID)`). Note `n:*` always matches the highest message, so the
    /// caller filters `> last`.
    pub fn uids_from(&mut self, from: u64) -> Result<Vec<u64>> {
        let (lines, _) = self.command(&format!("UID FETCH {from}:* (UID)"))?;
        let mut v: Vec<u64> = lines.iter().filter(|l| l.text.to_ascii_uppercase().contains(" FETCH ")).filter_map(|l| num_after(&l.text.to_ascii_uppercase(), "UID ")).collect();
        v.sort_unstable();
        v.dedup();
        Ok(v)
    }

    /// `(uid, flags)` of every message with UID ≥ `from` (`UID FETCH from:* (UID FLAGS)` — reads flags, sets none).
    pub fn uid_flags(&mut self, from: u64) -> Result<Vec<(u64, Vec<String>)>> {
        let (lines, _) = self.command(&format!("UID FETCH {from}:* (UID FLAGS)"))?;
        let mut v: Vec<(u64, Vec<String>)> = lines
            .iter()
            .filter(|l| l.text.to_ascii_uppercase().contains(" FETCH "))
            .filter_map(|l| {
                let uid = num_after(&l.text.to_ascii_uppercase(), "UID ")?;
                let flags = l.text.find("FLAGS (").map(|i| &l.text[i + 7..]).and_then(|r| r.find(')').map(|j| &r[..j])).map(|f| f.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
                Some((uid, flags))
            })
            .collect();
        v.sort_by_key(|x| x.0);
        v.dedup_by_key(|x| x.0);
        Ok(v)
    }

    /// Full raw messages for `uids` with `BODY.PEEK[]` (never sets `\Seen`).
    pub fn fetch_peek(&mut self, uids: &[u64]) -> Result<Vec<Fetched>> {
        if uids.is_empty() {
            return Ok(vec![]);
        }
        let set = uids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let (lines, _) = self.command(&format!("UID FETCH {set} (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[])"))?;
        let mut out = Vec::new();
        for l in lines {
            let up = l.text.to_ascii_uppercase();
            if !up.contains(" FETCH ") {
                continue;
            }
            let Some(uid) = num_after(&up, "UID ") else { continue };
            let flags = l.text.find("FLAGS (").map(|i| &l.text[i + 7..]).and_then(|r| r.find(')').map(|j| &r[..j])).map(|f| f.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
            let internal_date = up.find("INTERNALDATE \"").map(|i| &l.text[i + 14..]).and_then(|r| r.find('"').map(|j| r[..j].to_string()));
            let size = num_after(&up, "RFC822.SIZE ");
            let Some(raw) = l.literals.last().cloned() else { continue };
            out.push(Fetched { uid, flags, internal_date, size, raw });
        }
        Ok(out)
    }

    pub fn logout(&mut self) -> Result<()> {
        // the server answers `* BYE` then the tagged OK; a closed socket after BYE is fine
        match self.command("LOGOUT") {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("connection closed") => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn num_after(text: &str, key: &str) -> Option<u64> {
    let i = text.find(key)? + key.len();
    let digits: String = text[i..].chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// A scripted server: the bytes it will answer, and everything the client wrote.
    pub struct Fake {
        pub rx: Cursor<Vec<u8>>,
        pub tx: Vec<u8>,
    }
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.rx.read(b)
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.tx.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn only_read_only_commands_pass() {
        for ok in ["LOGIN \"a\" \"b\"", "EXAMINE \"INBOX\"", "UID FETCH 1:* (UID)", "UID FETCH 5,6 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[])", "LOGOUT"] {
            check_command(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in [
            "SELECT \"INBOX\"",
            "STORE 1 +FLAGS (\\Seen)",
            "UID STORE 1 +FLAGS (\\Seen)",
            "COPY 1 Trash",
            "UID MOVE 1 Trash",
            "EXPUNGE",
            "APPEND INBOX {3}",
            "DELETE INBOX",
            "UID FETCH 1 (BODY[])",
            "UID FETCH 1 (BODY[TEXT])",
            "UID FETCH 1 (RFC822)",
            "UID FETCH 1 (RFC822.TEXT)",
            "UID EXPUNGE 1",
        ] {
            assert!(check_command(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn examine_uid_fetch_and_peek_against_a_scripted_server() {
        let msg = b"From: a@example.com\r\nSubject: hi\r\n\r\nbody\r\n";
        let mut script = Vec::new();
        script.extend_from_slice(b"* OK IMAP ready\r\n");
        script.extend_from_slice(b"m1 OK LOGIN completed\r\n");
        script.extend_from_slice(b"* 2 EXISTS\r\n* OK [UIDVALIDITY 77] UIDs valid\r\n* OK [UIDNEXT 12] next\r\nm2 OK [READ-ONLY] EXAMINE completed\r\n");
        script.extend_from_slice(b"* 1 FETCH (UID 10)\r\n* 2 FETCH (UID 11)\r\nm3 OK done\r\n");
        script.extend_from_slice(format!("* 2 FETCH (UID 11 FLAGS (\\Seen) INTERNALDATE \"30-Nov-2026 15:10:11 +0000\" RFC822.SIZE {} BODY[] {{{}}}\r\n", msg.len(), msg.len()).as_bytes());
        script.extend_from_slice(msg);
        script.extend_from_slice(b")\r\nm4 OK done\r\n* BYE\r\nm5 OK bye\r\n");
        let mut c = Client::new(Fake { rx: Cursor::new(script), tx: vec![] }).unwrap();
        c.login("u@example.com", "s3cr\"et").unwrap();
        let e = c.examine("INBOX").unwrap();
        assert_eq!(e, Examined { exists: 2, uidvalidity: 77, uidnext: Some(12) });
        assert_eq!(c.uids_from(10).unwrap(), vec![10, 11]);
        let f = c.fetch_peek(&[11]).unwrap();
        assert_eq!((f[0].uid, f[0].flags.clone(), f[0].size, f[0].raw.as_slice()), (11, vec!["\\Seen".to_string()], Some(msg.len() as u64), &msg[..]));
        assert_eq!(f[0].internal_date.as_deref(), Some("30-Nov-2026 15:10:11 +0000"));
        c.logout().unwrap();
        let wire = String::from_utf8(c.stream.tx.clone()).unwrap();
        // what went out: only read-only verbs, the fetch is PEEK, the password is escaped on the wire but masked in the log
        assert!(wire.contains("m2 EXAMINE \"INBOX\"\r\n") && wire.contains("BODY.PEEK[]") && !wire.contains("SELECT") && !wire.contains("STORE"));
        assert_eq!(c.sent[0], "LOGIN ***");
        assert!(c.sent.iter().all(|s| !s.contains("s3cr")));
    }

    #[test]
    fn examine_without_read_only_aborts_and_login_errors_hide_the_password() {
        let script = b"* OK hi\r\nm1 NO [AUTHENTICATIONFAILED] bad pw hunter2\r\n".to_vec();
        let mut c = Client::new(Fake { rx: Cursor::new(script), tx: vec![] }).unwrap();
        let err = c.login("u", "hunter2").unwrap_err().to_string();
        assert!(err.contains("LOGIN failed") && !err.contains("hunter2"), "{err}");
        let script = b"* OK hi\r\n* 1 EXISTS\r\n* OK [UIDVALIDITY 5]\r\nm1 OK [READ-WRITE] SELECT completed\r\n".to_vec();
        let mut c = Client::new(Fake { rx: Cursor::new(script), tx: vec![] }).unwrap();
        assert!(c.examine("INBOX").unwrap_err().to_string().contains("READ-ONLY"));
    }
}
