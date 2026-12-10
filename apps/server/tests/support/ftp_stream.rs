//! Controlled FTP transfers use a real passive data connection and an exact RETR boundary.
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub enum RetrEnd {
    Completed,
    Disconnected,
}

pub fn stalled_retr(listener: &TcpListener, bytes: &[u8], sent: mpsc::Sender<()>) {
    retr(listener, |data| {
        data.write_all(bytes).unwrap();
        sent.send(()).unwrap();
        RetrEnd::Disconnected
    });
}

pub fn completed_retr(listener: &TcpListener) {
    retr(listener, |data| {
        data.write_all(b"firstend").unwrap();
        RetrEnd::Completed
    });
}

pub fn retr(listener: &TcpListener, transfer: impl FnOnce(&mut TcpStream) -> RetrEnd) {
    let until = Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                thread::sleep(Duration::from_millis(5))
            }
            other => panic!("origin accept: {other:?}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut input = BufReader::new(stream);
    fn exchange(input: &mut BufReader<TcpStream>, expected: &str, response: &str) {
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), expected);
        input.get_mut().write_all(response.as_bytes()).unwrap();
    }
    input.get_mut().write_all(b"220 Ready\r\n").unwrap();
    exchange(&mut input, "USER anonymous", "230 OK\r\n");
    exchange(&mut input, "TYPE I", "200 OK\r\n");
    exchange(&mut input, "SIZE pub/a.bin", "213 8\r\n");
    let data = TcpListener::bind("127.0.0.1:0").unwrap();
    exchange(
        &mut input,
        "EPSV",
        &format!(
            "229 Passive (|||{}|)\r\n",
            data.local_addr().unwrap().port()
        ),
    );
    exchange(&mut input, "RETR pub/a.bin", "150 OK\r\n");
    let mut socket = data.accept().unwrap().0;
    if let RetrEnd::Disconnected = transfer(&mut socket) {
        assert_eq!(
            input.read(&mut [0]).unwrap(),
            0,
            "stopped transfer must close the original control connection"
        );
    } else {
        drop(socket);
        input.get_mut().write_all(b"226 Complete\r\n").unwrap();
        exchange(&mut input, "SIZE pub/a.bin", "213 8\r\n");
    }
}

pub fn staging_with_len(parent: &Path, length: u64) -> PathBuf {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(entry) = fs::read_dir(parent)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.metadata().unwrap().len() == length)
        {
            return entry.path();
        }
        assert!(
            Instant::now() < until,
            "FTP staging never reached {length} bytes"
        );
        thread::sleep(Duration::from_millis(5));
    }
}
