// httptest - runs src/http.rs on Windows against made-up web servers, to see what it sends where.
//   cargo run --release
extern crate alloc;
mod spin {
    pub struct SpinLock<T>(std::sync::Mutex<T>);
    impl<T> SpinLock<T> {
        pub const fn new(v: T) -> Self { SpinLock(std::sync::Mutex::new(v)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
mod pic { pub fn ticks() -> u64 { 0 } }
mod heap { pub fn free_bytes() -> usize { 1 << 20 } }
mod tasks { pub fn should_stop() -> bool { false } }
mod net {
    use std::sync::Mutex;
    pub static ASKED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new()); // (where, the whole request)
    pub struct TcpStream { pub place: String, pub waiting: Vec<u8>, pub request: Vec<u8> }
    pub fn connect_name(host: &str, port: u16) -> Result<(TcpStream, ()), String> {
        Ok((TcpStream { place: format!("plain {host}:{port}"), waiting: vec![], request: vec![] }, ()))
    }
    impl TcpStream {
        pub fn write_all(&mut self, data: &[u8]) -> Result<(), &'static str> {
            self.request.extend_from_slice(data);
            if self.request.windows(4).any(|w| w == b"\r\n\r\n") {
                let text = String::from_utf8(std::mem::take(&mut self.request)).unwrap();
                let path = text.split(' ').nth(1).unwrap_or("").to_string();
                ASKED.lock().unwrap().push((self.place.clone(), text));
                // the path says what the server answers: /go?ADDRESS sends the browser there
                self.waiting = match path.strip_prefix("/go?") {
                    Some(to) => format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n").into_bytes(),
                    None => b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec(),
                };
            }
            Ok(())
        }
        pub fn read(&mut self, out: &mut Vec<u8>, _: u64) -> Result<usize, &'static str> {
            out.append(&mut self.waiting.clone());
            Ok(std::mem::take(&mut self.waiting).len())
        }
    }
}
mod tls {
    pub struct TlsStream(crate::net::TcpStream);
    impl TlsStream {
        pub fn connect(mut tcp: crate::net::TcpStream, _: &str) -> Result<TlsStream, String> {
            tcp.place = tcp.place.replace("plain", "secure");
            Ok(TlsStream(tcp))
        }
        pub fn write_all(&mut self, data: &[u8]) -> Result<(), String> { self.0.write_all(data).map_err(String::from) }
        pub fn read(&mut self, out: &mut Vec<u8>) -> Result<usize, String> { self.0.read(out, 0).map_err(String::from) }
    }
}
#[path = "../../../src/http.rs"]
#[allow(dead_code)]
mod http;

const HEADERS: &str = "Cookie: id=secret\r\nAUTHORIZATION: Bearer secret\r\nX-Other: kept\r\n";

fn main() {
    let mut failed = 0;
    let mut check = |name: &str, ok: bool| { println!("{}  {name}", if ok { "PASS" } else { "FAIL" }); failed += !ok as i32; };
    // the three ways a page or a file is fetched
    let get = |address: &str| http::get(address).map(|r| r.status);
    let request = |address: &str| http::request("GET", address, HEADERS, None, true).map(|r| r.status);
    let stream = |address: &str| http::stream(address, HEADERS, &mut |_, _| Ok(())).map(|r| r.status);
    let ways: [(&str, &dyn Fn(&str) -> Result<u16, String>); 3] = [("get", &get), ("request", &request), ("stream", &stream)];
    for (name, way) in ways {
        let run = |address: &str| { net::ASKED.lock().unwrap().clear(); let r = way(address); (r, std::mem::take(&mut *net::ASKED.lock().unwrap())) };
        let (r, asked) = run("https://bank.test/go?http://bank.test/login");
        check(&format!("{name}: https is never left for http"), r.is_err() && asked.len() == 1);
        let (r, asked) = run("http://a.test/go?https://a.test/x");
        check(&format!("{name}: http may become https"), r == Ok(200) && asked[1].0 == "secure a.test:443");
        let (r, asked) = run("https://a.test/go?/next");
        check(&format!("{name}: the same site keeps the login"), r == Ok(200) && asked.len() == 2 && (name == "get" || asked[1].1.contains("Cookie: id=secret\r\n") && asked[1].1.contains("Bearer")));
        for to in ["https://evil.test/", "https://a.test:8443/", "//evil.test/x"] {
            let (r, asked) = run(&format!("https://a.test/go?{to}"));
            check(&format!("{name}: {to} does not get the login"), r == Ok(200) && asked.len() == 2 && !asked[1].1.contains("secret") && (name == "get" || asked[1].1.contains("X-Other: kept\r\n")));
        }
        let (r, asked) = run("https://a.test/go?https://evil.test/go?https://a.test/back");
        check(&format!("{name}: the login does not come back later"), r == Ok(200) && asked.len() == 3 && !asked[2].1.contains("secret"));
        check(&format!("{name}: a round without end stops"), run("https://a.test/go?").0.is_err());
        for bad in ["http://a.test/x\r\nX-Evil: 1", "http://a.test\r\nX-Evil: 1/", "http://a.test/\0"] {
            let (r, asked) = run(bad);
            check(&format!("{name}: {bad:?} is refused"), r.is_err() && asked.is_empty());
        }
    }
    net::ASKED.lock().unwrap().clear();
    let bad = ["", "GET / HTTP/1.1\r\nX-Evil: 1\r\n\r\nGET", "GE T"].iter().all(|m| http::request(m, "http://a.test/", "", None, true).is_err());
    check("a strange method is refused", bad && net::ASKED.lock().unwrap().is_empty());
    let r = http::request("POST", "http://a.test/", "X-A: 1\rX-Evil: 1\r\nX-B: 2\r\n", Some(b"hi"), true);
    let sent = net::ASKED.lock().unwrap()[0].1.clone();
    check("a header with a hidden line in it is left out", r.is_ok() && !sent.contains("Evil") && sent.contains("X-B: 2\r\n"));
    println!("{}", if failed == 0 { "all good" } else { "SOMETHING IS WRONG" });
    std::process::exit(failed);
}
