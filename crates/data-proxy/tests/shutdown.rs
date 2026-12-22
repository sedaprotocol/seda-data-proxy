//! `dataproxy run` stops cleanly on SIGTERM and SIGINT.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Proxy {
	child: Child,
	port: u16,
	dir: PathBuf,
}

impl Proxy {
	/// Starts the binary and returns once `ready` shows up in its output.
	fn start(name: &str, config: &str, ready: &str) -> Proxy {
		let dir = std::env::temp_dir().join(format!("dataproxy-shutdown-{name}-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		std::fs::write(dir.join("config.json"), config).unwrap();
		let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
		let mut child = Command::new(env!("CARGO_BIN_EXE_dataproxy"))
			.args(["run", "--disable-proof", "--skip-registration-check", "--port", &port.to_string()])
			.current_dir(&dir)
			.env("SEDA_DATA_PROXY_PRIVATE_KEY", "01".repeat(32))
			.env("PYTH_TEST_KEY", "test")
			.env("LOG_FILE_ENABLED", "false")
			.env_remove("LOG_LEVEL")
			.stdout(Stdio::piped())
			.stderr(Stdio::null())
			.spawn()
			.unwrap();
		let stdout = BufReader::new(child.stdout.take().unwrap());
		let (lines, output) = mpsc::channel();
		// Keeps draining stdout so the child never blocks on a full pipe.
		std::thread::spawn(move || {
			for line in stdout.lines().map_while(Result::ok) {
				let _ = lines.send(line);
			}
		});
		let proxy = Proxy { child, port, dir };
		while !output.recv_timeout(Duration::from_secs(20)).expect("proxy did not start").contains(ready) {}
		proxy
	}

	fn signal(&self, signal: i32) {
		assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
	}

	/// The exit code, or a panic when the process outlives `limit`. `None`
	/// means it was killed by the signal instead of handling it.
	fn exit_code(&mut self, limit: Duration) -> Option<i32> {
		let start = Instant::now();
		loop {
			if let Some(status) = self.child.try_wait().unwrap() {
				return status.code();
			}
			assert!(start.elapsed() < limit, "still running after {limit:?}");
			std::thread::sleep(Duration::from_millis(10));
		}
	}

	fn request(&self) -> TcpStream {
		let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
		stream.write_all(b"GET /proxy/slow HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
		stream
	}
}

impl Drop for Proxy {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		let _ = std::fs::remove_dir_all(&self.dir);
	}
}

/// An upstream that reports each request and answers it after `delay`.
fn slow_upstream(delay: Duration) -> (String, mpsc::Receiver<()>) {
	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let address = listener.local_addr().unwrap();
	let (received, requests) = mpsc::channel();
	std::thread::spawn(move || {
		for stream in listener.incoming() {
			let mut stream = stream.unwrap();
			let _ = stream.read(&mut [0; 4096]);
			let _ = received.send(());
			std::thread::sleep(delay);
			let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 4\r\nconnection: close\r\n\r\ndone");
		}
	});
	let config = format!(r#"{{"routes":[{{"path":"/slow","upstreamUrl":"http://{address}/"}}]}}"#);
	(config, requests)
}

const READY: &str = "Proxy routes is at";

#[test]
fn exits_with_code_0_on_sigterm_and_sigint() {
	for (name, signal) in [("term", libc::SIGTERM), ("int", libc::SIGINT)] {
		let (config, _requests) = slow_upstream(Duration::ZERO);
		let mut proxy = Proxy::start(name, &config, READY);
		proxy.signal(signal);
		assert_eq!(proxy.exit_code(Duration::from_secs(3)), Some(0), "{name}");
	}
}

#[test]
fn finishes_active_requests_and_closes_idle_connections() {
	let (config, requests) = slow_upstream(Duration::from_millis(700));
	let mut proxy = Proxy::start("active", &config, READY);

	// A keep-alive connection that already got its response.
	let mut idle = proxy.request();
	requests.recv_timeout(Duration::from_secs(5)).unwrap();
	assert!(idle.read(&mut [0; 4096]).unwrap() > 0);

	let mut active = proxy.request();
	requests.recv_timeout(Duration::from_secs(5)).unwrap();
	proxy.signal(libc::SIGTERM);
	let mut response = String::new();
	active.read_to_string(&mut response).unwrap();
	assert!(response.starts_with("HTTP/1.1 200") && response.ends_with("done"), "{response}");
	assert_eq!(proxy.exit_code(Duration::from_secs(3)), Some(0));
}

#[test]
fn stops_waiting_for_active_requests_after_the_timeout_or_a_second_signal() {
	for (name, second_signal, limit) in [("timeout", false, 8), ("second", true, 3)] {
		let (config, requests) = slow_upstream(Duration::from_secs(60));
		let mut proxy = Proxy::start(name, &config, READY);
		let _active = proxy.request();
		requests.recv_timeout(Duration::from_secs(5)).unwrap();
		proxy.signal(libc::SIGTERM);
		if second_signal {
			std::thread::sleep(Duration::from_millis(200));
			proxy.signal(libc::SIGTERM);
		}
		assert_eq!(proxy.exit_code(Duration::from_secs(limit)), Some(0), "{name}");
	}
}

#[test]
fn stops_while_a_module_is_still_connecting() {
	let config = r#"{
		"modules": [{
			"name": "pyth", "type": "pyth-lazer", "pythLazerApiKeyEnvKey": "PYTH_TEST_KEY",
			"streamUrls": ["ws://127.0.0.1:1"], "numConnections": 1, "priceFeedIds": [{ "name": "BTC", "id": 1, "channel": "fixed_rate@200ms" }]
		}],
		"routes": []
	}"#;
	let mut proxy = Proxy::start("startup", config, "Using config");
	std::thread::sleep(Duration::from_millis(300));
	assert!(TcpStream::connect(("127.0.0.1", proxy.port)).is_err(), "should still be starting");
	proxy.signal(libc::SIGTERM);
	assert_eq!(proxy.exit_code(Duration::from_secs(3)), Some(0));
}
