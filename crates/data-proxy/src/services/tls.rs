//! Outbound TLS settings shared by every HTTP and WebSocket client, honouring
//! `NODE_TLS_REJECT_UNAUTHORIZED=0` like Node does for fetch and `ws`.

use std::sync::{Arc, LazyLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Response;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

pub use data_proxy_sdk::tls::{apply_to_reqwest, reject_unauthorized};

/// Accepts any certificate chain and host name, but still checks the handshake
/// signatures (Node's `rejectUnauthorized: false`).
#[derive(Debug)]
struct AcceptAnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCertificate {
	fn verify_server_cert(
		&self,
		_end_entity: &CertificateDer<'_>,
		_intermediates: &[CertificateDer<'_>],
		_server_name: &ServerName<'_>,
		_ocsp_response: &[u8],
		_now: UnixTime,
	) -> Result<ServerCertVerified, rustls::Error> {
		Ok(ServerCertVerified::assertion())
	}

	fn verify_tls12_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, rustls::Error> {
		verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
	}

	fn verify_tls13_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, rustls::Error> {
		verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
	}

	fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
		self.0.signature_verification_algorithms.supported_schemes()
	}
}

static INSECURE_WS_CONNECTOR: LazyLock<Connector> = LazyLock::new(|| {
	// Same provider reqwest and tokio-tungstenite use in this build.
	#[allow(deprecated)]
	let provider = Arc::new(rustls::crypto::ring::default_provider());
	let config = rustls::ClientConfig::builder_with_provider(provider.clone())
		.with_safe_default_protocol_versions()
		.expect("ring supports the default protocol versions")
		.dangerous()
		.with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate(provider)))
		.with_no_client_auth();
	Connector::Rustls(Arc::new(config))
});

/// `None` = tokio-tungstenite's default (webpki roots, full verification).
fn ws_connector() -> Option<Connector> {
	if reject_unauthorized() {
		None
	} else {
		Some(INSECURE_WS_CONNECTOR.clone())
	}
}

/// `tokio_tungstenite::connect_async` with the shared TLS settings.
pub async fn connect_ws<R>(request: R) -> Result<(WebSocketStream<MaybeTlsStream<TcpStream>>, Response), WsError>
where
	R: IntoClientRequest + Unpin,
{
	tokio_tungstenite::connect_async_tls_with_config(request, None, false, ws_connector()).await
}
