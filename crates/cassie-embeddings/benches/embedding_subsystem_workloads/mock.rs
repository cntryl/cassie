use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(4);
const HEADER_BYTES_LIMIT: u64 = 8 * 1024;
const REQUEST_BYTES_LIMIT: usize = 128 * 1024;

pub(super) struct CapturedRequest {
    pub(super) line: String,
    pub(super) authorization: Option<String>,
    pub(super) body: Vec<u8>,
}

#[derive(Clone, Copy)]
pub(super) enum Framing {
    ContentLength,
    DeclaredOnly,
    Chunked,
}

pub(super) struct Reply {
    wire: Vec<u8>,
}

impl Reply {
    pub(super) fn new(status: &str, framing: Framing, body: &[u8]) -> Self {
        let mut wire =
            format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\n")
                .into_bytes();
        match framing {
            Framing::ContentLength | Framing::DeclaredOnly => {
                write!(wire, "Content-Length: {}\r\n\r\n", body.len()).expect("length header");
                if matches!(framing, Framing::ContentLength) {
                    wire.extend_from_slice(body);
                }
            }
            Framing::Chunked => {
                wire.extend_from_slice(b"Transfer-Encoding: chunked\r\n\r\n");
                for chunk in body.chunks(32) {
                    write!(wire, "{:x}\r\n", chunk.len()).expect("chunk header");
                    wire.extend_from_slice(chunk);
                    wire.extend_from_slice(b"\r\n");
                }
                wire.extend_from_slice(b"0\r\n\r\n");
            }
        }
        Self { wire }
    }
}

struct State {
    stopping: AtomicBool,
    capturing: AtomicBool,
    requests: AtomicUsize,
    captured: Mutex<Vec<CapturedRequest>>,
}

pub(super) struct Server {
    address: SocketAddr,
    state: Arc<State>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    pub(super) fn start(replies: Vec<Reply>) -> Self {
        assert!(!replies.is_empty());
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("owned embedding benchmark listener");
        let address = listener.local_addr().expect("embedding listener address");
        let state = Arc::new(State {
            stopping: AtomicBool::new(false),
            capturing: AtomicBool::new(true),
            requests: AtomicUsize::new(0),
            captured: Mutex::new(Vec::new()),
        });
        let worker_state = Arc::clone(&state);
        let worker = thread::spawn(move || loop {
            let (mut stream, _) = listener.accept().expect("accept embedding request");
            if worker_state.stopping.load(Ordering::Acquire) {
                break;
            }
            stream
                .set_read_timeout(Some(IO_TIMEOUT))
                .expect("read timeout");
            stream
                .set_write_timeout(Some(IO_TIMEOUT))
                .expect("write timeout");
            stream.set_nodelay(true).expect("disable Nagle delay");
            let capture = worker_state.capturing.load(Ordering::Acquire);
            if let Some(request) = read_request(&mut stream, capture) {
                worker_state
                    .captured
                    .lock()
                    .expect("request history")
                    .push(request);
            }
            let ordinal = worker_state.requests.fetch_add(1, Ordering::AcqRel);
            stream
                .write_all(&replies[ordinal % replies.len()].wire)
                .expect("embedding reply");
        });
        Self {
            address,
            state,
            worker: Some(worker),
        }
    }

    pub(super) fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    pub(super) fn requests(&self) -> usize {
        self.state.requests.load(Ordering::Acquire)
    }

    pub(super) fn take_preflight_requests(&self) -> Vec<CapturedRequest> {
        self.state.capturing.store(false, Ordering::Release);
        std::mem::take(&mut *self.state.captured.lock().expect("request history"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.state.stopping.store(true, Ordering::Release);
        // A local connection wakes accept synchronously without a polling delay.
        match TcpStream::connect_timeout(&self.address, IO_TIMEOUT) {
            Ok(_wake) => {
                let joined = self.worker.take().expect("owned embedding server").join();
                if !thread::panicking() {
                    joined.expect("embedding server shutdown");
                }
            }
            Err(error) if !thread::panicking() => panic!("wake embedding server: {error}"),
            Err(_) => {}
        }
    }
}

fn read_request(stream: &mut TcpStream, capture: bool) -> Option<CapturedRequest> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut headers = (&mut reader).take(HEADER_BYTES_LIMIT);
    headers
        .read_line(&mut line)
        .expect("embedding request line");
    assert!(line.starts_with("POST "));
    let captured_line = capture.then(|| line.trim_end().to_owned());
    let mut content_length = None;
    let mut authorization = None;
    loop {
        line.clear();
        assert!(
            headers
                .read_line(&mut line)
                .expect("embedding request header")
                > 0,
            "embedding request must end its headers within the fixture limit"
        );
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').expect("request header separator");
        if name.eq_ignore_ascii_case("Content-Length") {
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .expect("request content length"),
            );
        } else if capture && name.eq_ignore_ascii_case("Authorization") {
            authorization = Some(value.trim().to_owned());
        }
    }
    let length = content_length.expect("embedding request declares its body length");
    assert!(length <= REQUEST_BYTES_LIMIT);
    if let Some(line) = captured_line {
        let mut body = vec![0; length];
        reader
            .read_exact(&mut body)
            .expect("embedding request body");
        Some(CapturedRequest {
            line,
            authorization,
            body,
        })
    } else {
        let received = std::io::copy(
            &mut reader.take(u64::try_from(length).expect("request length fits u64")),
            &mut std::io::sink(),
        )
        .expect("consume embedding request body");
        assert_eq!(
            usize::try_from(received).expect("received length fits usize"),
            length
        );
        None
    }
}
