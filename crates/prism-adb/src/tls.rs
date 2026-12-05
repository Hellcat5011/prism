//! TLS 1.3 for Wireless debugging (pairing and connections). Like adb, the client shows its
//! key's certificate and does not check the phone's (pairing proves the phone through the
//! code; the phone checks our key against the ones it trusts).

use crate::key::AdbKey;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring as provider, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

#[derive(Debug)]
struct AnyServer(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyServer {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("adb: TLS 1.2 is not used".into()))
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        // The handshake must still be signed by the certificate's key.
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub fn client_config(key: &AdbKey) -> Result<Arc<ClientConfig>, String> {
    let provider = Arc::new(provider::default_provider());
    let cert = CertificateDer::from(key.certificate_der()?);
    let pk = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.pkcs8_der().to_vec()));
    let cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer(provider)))
        .with_client_auth_cert(vec![cert], pk)
        .map_err(|e| format!("adb TLS key: {e}"))?;
    Ok(Arc::new(cfg))
}

/// Finish the handshake on `tcp` (blocking).
pub fn handshake(cfg: Arc<ClientConfig>, mut tcp: TcpStream) -> io::Result<(ClientConnection, TcpStream)> {
    let name = ServerName::try_from("adb.local").unwrap().to_owned();
    let mut conn = ClientConnection::new(cfg, name).map_err(io::Error::other)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp)?;
    }
    Ok((conn, tcp))
}

/// Run the TLS connection on its own thread and hand back the plain side as a socket, so
/// the ADB layer can read and write from different threads.
pub fn bridge(conn: ClientConnection, tcp: TcpStream) -> io::Result<UnixStream> {
    let (ours, theirs) = UnixStream::pair()?;
    std::thread::Builder::new().name("prism-adb-tls".into()).spawn(move || {
        let _ = pump(conn, tcp, theirs);
    })?;
    Ok(ours)
}

fn pump(mut conn: ClientConnection, mut tcp: TcpStream, mut plain: UnixStream) -> io::Result<()> {
    tcp.set_nonblocking(true)?;
    plain.set_nonblocking(true)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // Push out whatever TLS has to send.
        while conn.wants_write() {
            match conn.write_tls(&mut tcp) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        let mut fds = [
            libc::pollfd { fd: tcp.as_raw_fd(), events: libc::POLLIN | if conn.wants_write() { libc::POLLOUT } else { 0 }, revents: 0 },
            libc::pollfd { fd: plain.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            match conn.read_tls(&mut tcp) {
                Ok(0) => return Ok(()),
                Ok(_) => {
                    conn.process_new_packets().map_err(io::Error::other)?;
                    loop {
                        match conn.reader().read(&mut buf) {
                            Ok(0) => return Ok(()),
                            Ok(n) => write_blocking(&mut plain, &buf[..n])?,
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(e) => return Err(e),
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            match plain.read(&mut buf) {
                Ok(0) => {
                    // The ADB side is gone: close the TLS session.
                    conn.send_close_notify();
                    while conn.wants_write() {
                        if conn.write_tls(&mut tcp).is_err() {
                            break;
                        }
                    }
                    return Ok(());
                }
                Ok(n) => conn.writer().write_all(&buf[..n])?,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
    }
}

/// Write all of `data` to a non-blocking socket, waiting while it is full.
fn write_blocking(s: &mut UnixStream, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match s.write(data) {
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut p = libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
                unsafe { libc::poll(&mut p, 1, 1000) };
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
