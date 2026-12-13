use super::{net::io_error_code, socket::TcpTransport};
use crate::{
    host::{byte_array, bytes, set_str},
    js_string,
};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor, verify_server_name,
    },
    crypto::{
        WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls12_signature, verify_tls13_signature,
    },
    pki_types::{
        CertificateDer, CertificateRevocationListDer, PrivateKeyDer, ServerName, UnixTime,
        pem::PemObject,
    },
    server::{ParsedCertificate, ResolvesServerCertUsingSni},
};
use std::{
    io,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll},
};
use tokio::{
    io::{
        self as aio, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf,
        WriteHalf,
    },
    net::TcpStream,
    sync::Mutex,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};
use v8::{Local, PinScope, Value};
use x509_parser::prelude::{CertificateRevocationList, FromDer, X509Certificate};

type Stream = TlsStream<PrefixedStream>;
const TLS_READ_SIZE: usize = 16 * 1024;

struct PrefixedStream {
    tcp: TcpStream,
    prefix: io::Cursor<Vec<u8>>,
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.prefix.position() < self.prefix.get_ref().len() as u64 {
            Pin::new(&mut self.prefix).poll_read(cx, buf)
        } else {
            Pin::new(&mut self.tcp).poll_read(cx, buf)
        }
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

pub(super) struct TlsIo {
    pub(super) socket: socket2::Socket,
    reader: Mutex<(ReadHalf<Stream>, Box<[u8; TLS_READ_SIZE]>)>,
    writer: Mutex<WriteHalf<Stream>>,
}

impl TlsIo {
    pub(super) async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        let (reader, buffer) = &mut *self.reader.lock().await;
        let n = reader.read(buffer.as_mut()).await?;
        Ok((n != 0).then(|| buffer[..n].to_vec()))
    }

    pub(super) async fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        let mut writer = self.writer.lock().await;
        writer.write_all(bytes).await?;
        writer.flush().await
    }

    pub(super) async fn shutdown(&self) -> io::Result<()> {
        self.writer.lock().await.shutdown().await
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: OnceLock<Arc<rustls::crypto::CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(aws_lc_rs::default_provider()))
        .clone()
}

fn property<'s>(
    scope: &mut PinScope<'s, '_>,
    options: Local<'s, v8::Object>,
    name: &str,
) -> Option<Local<'s, Value>> {
    let key = js_string(scope, name);
    options.get(scope, key)
}

fn list(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Result<Vec<Vec<u8>>, String> {
    let value = Local::<v8::Array>::try_from(value).map_err(|_| "Expected a TLS option array")?;
    (0..value.length())
        .map(|i| {
            let item = value.get_index(scope, i).ok_or("Invalid TLS option")?;
            bytes(scope, item).ok_or_else(|| "Invalid TLS option".into())
        })
        .collect()
}

fn pem_items<T: PemObject>(inputs: Vec<Vec<u8>>, expected: &str) -> Result<Vec<T>, String> {
    let mut output = Vec::new();
    for input in inputs {
        let start = output.len();
        for item in T::pem_slice_iter(&input) {
            output.push(item.map_err(|err| err.to_string())?);
        }
        if output.len() == start {
            return Err(format!("Expected a PEM {expected}"));
        }
    }
    Ok(output)
}

fn current_crls(
    crls: &[CertificateRevocationListDer<'static>],
) -> Result<Vec<CertificateRevocationListDer<'static>>, String> {
    let parsed = crls
        .iter()
        .map(|der| CertificateRevocationList::from_der(der.as_ref()).map(|(_, crl)| crl))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| err.to_string())?;
    let now = UnixTime::now().as_secs() as i64;
    let scope = |crl: &CertificateRevocationList<'_>| {
        let mut scope = [None, None];
        for ext in crl.extensions() {
            match ext.oid.as_bytes() {
                // Authority Key Identifier and Issuing Distribution Point.
                [0x55, 0x1d, 35] => scope[0] = Some(ext.value.to_vec()),
                [0x55, 0x1d, 28] => scope[1] = Some(ext.value.to_vec()),
                _ => {}
            }
        }
        scope
    };
    let scopes: Vec<_> = parsed.iter().map(scope).collect();
    Ok(crls
        .iter()
        .zip(&parsed)
        .enumerate()
        .filter(|(i, (_, crl))| {
            !crl.next_update().is_some_and(|end| end.timestamp() < now)
                || !parsed.iter().enumerate().any(|(j, newer)| {
                    newer.issuer().as_raw() == crl.issuer().as_raw()
                        && scopes[*i] == scopes[j]
                        && newer.last_update() > crl.last_update()
                        && newer.last_update().timestamp() <= now
                        && newer
                            .next_update()
                            .is_some_and(|end| end.timestamp() >= now)
                })
        })
        .map(|(_, (der, _))| der.clone())
        .collect())
}

fn alpn<'s>(
    scope: &mut PinScope<'s, '_>,
    options: Local<'s, v8::Object>,
) -> Result<Vec<Vec<u8>>, String> {
    let value = property(scope, options, "alpn").ok_or("Invalid ALPN options")?;
    let values = list(scope, value)?;
    if values.iter().any(|p| p.is_empty() || p.len() > 255) {
        return Err("ALPN protocol identifiers must contain 1–255 bytes".into());
    }
    Ok(values)
}

pub(super) fn server_config<'s>(
    scope: &mut PinScope<'s, '_>,
    options: Local<'s, v8::Object>,
) -> Result<Arc<ServerConfig>, String> {
    let cert = property(scope, options, "cert").ok_or("Invalid TLS certificate")?;
    let key = property(scope, options, "key").ok_or("Invalid TLS key")?;
    let builder = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())?
        .with_no_client_auth();
    let mut config = if cert.is_undefined() && key.is_undefined() {
        builder.with_cert_resolver(Arc::new(ResolvesServerCertUsingSni::new()))
    } else {
        let (certs, key) = server_credentials(scope, cert, key)?;
        builder
            .with_single_cert(certs, key)
            .map_err(|err| err.to_string())?
    };
    config.alpn_protocols = alpn(scope, options)?;
    Ok(Arc::new(config))
}

fn server_credentials(
    scope: &mut PinScope<'_, '_>,
    cert: Local<Value>,
    key: Local<Value>,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let certs = pem_items(list(scope, cert)?, "certificate")?;
    if key.is_undefined() {
        return Err("A private key is required with the TLS certificate".into());
    }
    let key = bytes(scope, key).ok_or("Invalid TLS key")?;
    let key = PrivateKeyDer::from_pem_slice(&key).map_err(|err| err.to_string())?;
    Ok((certs, key))
}

pub(super) fn quic_server_config<'s>(
    scope: &mut PinScope<'s, '_>,
    options: Local<'s, v8::Object>,
) -> Result<Arc<ServerConfig>, String> {
    let cert = property(scope, options, "cert").ok_or("Invalid TLS certificate")?;
    let key = property(scope, options, "key").ok_or("Invalid TLS key")?;
    let (certs, key) = server_credentials(scope, cert, key)?;
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|err| err.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| err.to_string())?;
    config.alpn_protocols = vec![b"h3".to_vec()];
    Ok(Arc::new(config))
}

#[derive(Debug)]
pub(super) struct VerifyServer {
    roots: Arc<RootCertStore>,
    crl_verifiers: Vec<Arc<WebPkiServerVerifier>>,
    algorithms: WebPkiSupportedAlgorithms,
    reject: bool,
    failure: std::sync::Mutex<Option<&'static str>>,
}

impl ServerCertVerifier for VerifyServer {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let result = if self.crl_verifiers.is_empty() {
            ParsedCertificate::try_from(cert).and_then(|cert| {
                verify_server_cert_signed_by_trust_anchor(
                    &cert,
                    &self.roots,
                    chain,
                    now,
                    self.algorithms.all,
                )?;
                verify_server_name(&cert, name)
            })
        } else {
            self.crl_verifiers.iter().try_for_each(|verifier| {
                verifier
                    .verify_server_cert(cert, chain, name, ocsp, now)
                    .map(|_| ())
            })
        };
        match result {
            Ok(()) => Ok(ServerCertVerified::assertion()),
            Err(err) if self.reject => Err(err),
            Err(err) => {
                *self.failure.lock().unwrap() = Some(tls_code(&err));
                Ok(ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, sig, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, sig, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn tls_code(error: &rustls::Error) -> &'static str {
    use rustls::CertificateError::*;
    match error {
        rustls::Error::InvalidCertificate(err) => match err {
            NotValidForName | NotValidForNameContext { .. } => "ERR_TLS_CERT_ALTNAME_INVALID",
            UnknownIssuer => "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
            Revoked => "CERT_REVOKED",
            UnknownRevocationStatus => "UNABLE_TO_GET_CRL",
            ExpiredRevocationList | ExpiredRevocationListContext { .. } => "CRL_HAS_EXPIRED",
            Expired | ExpiredContext { .. } => "CERT_HAS_EXPIRED",
            NotValidYet | NotValidYetContext { .. } => "CERT_NOT_YET_VALID",
            _ => "ERR_TLS_CERT_INVALID",
        },
        rustls::Error::NoApplicationProtocol => "ERR_SSL_NO_APPLICATION_PROTOCOL",
        _ => "ERR_TLS_HANDSHAKE_FAILED",
    }
}

pub(super) enum Handshake {
    Client(
        Arc<ClientConfig>,
        ServerName<'static>,
        Option<Arc<VerifyServer>>,
    ),
    Server(Arc<ServerConfig>),
}

impl Handshake {
    pub(super) fn client<'s>(
        scope: &mut PinScope<'s, '_>,
        options: Local<'s, v8::Object>,
    ) -> Result<Self, String> {
        static DEFAULT_ROOTS: OnceLock<Arc<RootCertStore>> = OnceLock::new();
        let ca = property(scope, options, "ca").ok_or("Invalid TLS CA")?;
        let roots = if ca.is_undefined() {
            DEFAULT_ROOTS
                .get_or_init(|| {
                    Arc::new(RootCertStore::from_iter(
                        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
                    ))
                })
                .clone()
        } else {
            let mut roots = RootCertStore::empty();
            for cert in pem_items(list(scope, ca)?, "certificate")? {
                roots.add(cert).map_err(|err| err.to_string())?;
            }
            Arc::new(roots)
        };
        let servername = property(scope, options, "name").ok_or("Missing TLS server name")?;
        let servername = crate::host::string(scope, servername).ok_or("Invalid TLS server name")?;
        let name = ServerName::try_from(servername).map_err(|err| err.to_string())?;
        let provider = provider();
        let crl = property(scope, options, "crl").ok_or("Invalid TLS CRL")?;
        let mut crl_verifiers = Vec::new();
        if !crl.is_undefined() {
            let crls: Vec<CertificateRevocationListDer<'static>> =
                pem_items(list(scope, crl)?, "certificate revocation list")?;
            let crls = current_crls(&crls)?;
            if !crls.is_empty() {
                crl_verifiers.push(
                    WebPkiServerVerifier::builder_with_provider(roots.clone(), provider.clone())
                        .with_crls(crls.iter().cloned())
                        .enforce_revocation_expiration()
                        .build()
                        .map_err(|err| err.to_string())?,
                );
                // The combined verifier requires coverage for the whole chain but
                // checks only the first CRL per issuer. Check the rest independently.
                for crl in crls.into_iter().skip(1) {
                    crl_verifiers.push(
                        WebPkiServerVerifier::builder_with_provider(
                            roots.clone(),
                            provider.clone(),
                        )
                        .with_crls([crl])
                        .allow_unknown_revocation_status()
                        .enforce_revocation_expiration()
                        .build()
                        .map_err(|err| err.to_string())?,
                    );
                }
            }
        }
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|err| err.to_string())?;
        let reject = !property(scope, options, "rejectUnauthorized").is_some_and(|v| v.is_false());
        let (builder, verifier) = if !reject || !crl_verifiers.is_empty() {
            let verifier = Arc::new(VerifyServer {
                roots,
                crl_verifiers,
                algorithms: provider.signature_verification_algorithms,
                reject,
                failure: Default::default(),
            });
            (
                builder
                    .dangerous()
                    .with_custom_certificate_verifier(verifier.clone()),
                Some(verifier),
            )
        } else {
            (builder.with_root_certificates(roots), None)
        };
        let mut config = builder.with_no_client_auth();
        config.enable_sni = !property(scope, options, "sni").is_some_and(|v| v.is_false());
        config.alpn_protocols = alpn(scope, options)?;
        Ok(Self::Client(Arc::new(config), name, verifier))
    }

    pub(super) async fn run(
        self,
        transport: TcpTransport,
        prefix: Vec<u8>,
    ) -> io::Result<(TlsIo, Peer)> {
        let stream = PrefixedStream {
            tcp: transport.into_stream(),
            prefix: io::Cursor::new(prefix),
        };
        let (stream, servername, failure) = match self {
            Self::Client(config, name, verifier) => {
                let stream = TlsConnector::from(config).connect(name, stream).await?;
                let failure = verifier.and_then(|verifier| *verifier.failure.lock().unwrap());
                (Stream::from(stream), None, failure)
            }
            Self::Server(config) => {
                let stream = TlsAcceptor::from(config).accept(stream).await?;
                let name = stream.get_ref().1.server_name().map(str::to_owned);
                (Stream::from(stream), name, None)
            }
        };
        let (socket, session) = stream.get_ref();
        let socket = socket2::SockRef::from(&socket.tcp).try_clone()?;
        let peer = Peer {
            certificate: session
                .peer_certificates()
                .and_then(|chain| chain.first())
                .map(|cert| cert.as_ref().to_vec()),
            alpn: session.alpn_protocol().map(<[u8]>::to_vec),
            servername,
            failure,
        };
        let (reader, writer) = aio::split(stream);
        Ok((
            TlsIo {
                socket,
                reader: Mutex::new((reader, Box::new([0; TLS_READ_SIZE]))),
                writer: Mutex::new(writer),
            },
            peer,
        ))
    }
}

pub(super) struct Peer {
    certificate: Option<Vec<u8>>,
    alpn: Option<Vec<u8>>,
    servername: Option<String>,
    failure: Option<&'static str>,
}

pub(super) fn error<'s>(scope: &mut PinScope<'s, '_>, err: &io::Error) -> Option<Local<'s, Value>> {
    let code = if let Some(error) = err
        .get_ref()
        .and_then(|source| source.downcast_ref::<rustls::Error>())
    {
        tls_code(error)
    } else if err.kind() == io::ErrorKind::UnexpectedEof {
        "ECONNRESET"
    } else {
        io_error_code(err)
    };
    crate::host::coded_error(scope, &err.to_string(), &[("code", code)])
}

impl Peer {
    pub(super) fn to_js<'s>(self, scope: &mut PinScope<'s, '_>) -> Option<Local<'s, Value>> {
        let object = v8::Object::new(scope);
        if let Some(name) = self.servername {
            set_str(scope, object, "servername", &name)?;
        }
        if let Some(failure) = self.failure {
            set_str(scope, object, "authorizationError", failure)?;
        }
        if let Some(protocol) = self.alpn {
            let key = js_string(scope, "alpn");
            let protocol =
                v8::String::new_from_one_byte(scope, &protocol, v8::NewStringType::Normal)?;
            object.set(scope, key, protocol.into())?;
        }
        if let Some(raw) = self.certificate {
            let certificate = v8::Object::new(scope);
            if let Ok((_, parsed)) = X509Certificate::from_der(&raw) {
                for (key, name) in [("subject", parsed.subject()), ("issuer", parsed.issuer())] {
                    let result = v8::Object::new(scope);
                    if let Some(cn) = name
                        .iter_common_name()
                        .next()
                        .and_then(|cn| cn.as_str().ok())
                    {
                        set_str(scope, result, "CN", cn)?;
                    }
                    let key = js_string(scope, key);
                    certificate.set(scope, key, result.into())?;
                }
                let serial = parsed
                    .raw_serial_as_string()
                    .replace(':', "")
                    .to_ascii_uppercase();
                set_str(scope, certificate, "serialNumber", &serial)?;
            }
            let key = js_string(scope, "raw");
            let value = byte_array(scope, raw)?;
            certificate.set(scope, key, value)?;
            let key = js_string(scope, "certificate");
            object.set(scope, key, certificate.into())?;
        }
        Some(object.into())
    }
}
