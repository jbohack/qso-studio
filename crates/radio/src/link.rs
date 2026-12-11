//! The byte link to the radio: a serial port (through the `serialport` crate), a TCP connection
//! to Hamlib's rigctld, or an in-memory radio in tests.

use std::io;
use std::time::Duration;

/// What the radio's link must do. Two handles to the same port are used: one (shared, under a
/// lock) for writes from any thread, so PTT never waits behind a poll; one owned by the CAT
/// thread for reading answers.
pub trait Link: Send {
    /// Writes the whole command.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Reads what has arrived, waiting up to about 0.1 s for something (Ok(0) if nothing came:
    /// termios VMIN 0, VTIME 1).
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Discards anything received but not read (tcflush TCIFLUSH).
    fn clear_input(&mut self) -> io::Result<()>;
    /// Sets the RTS line (PTT by RTS).
    fn set_rts(&mut self, on: bool) -> io::Result<()>;
    /// Sets the DTR line (PTT by DTR).
    fn set_dtr(&mut self, on: bool) -> io::Result<()>;
    /// A second handle to the same port.
    fn try_clone(&self) -> io::Result<Box<dyn Link>>;
    /// The OS handle (file descriptor, or Windows HANDLE / SOCKET), for the crash-time unkey.
    fn raw_handle(&self) -> Option<i64> {
        None
    }
    /// The handle is a network socket (Windows writes to those with `send`, not `WriteFile`).
    fn is_socket(&self) -> bool {
        false
    }
}

/// Serial port settings for CAT: 8 data bits, no parity, 1 or 2 stop bits (Yaesu wants 2), no
/// hardware flow control (CRTSCTS off), opened exclusively (TIOCEXCL).
pub struct SerialLink {
    port: Native,
}

#[cfg(unix)]
type Native = serialport::TTYPort;
#[cfg(windows)]
type Native = serialport::COMPort;

/// How long one read waits for data: VTIME 1 = 0.1 s.
const READ_WAIT: Duration = Duration::from_millis(100);

impl SerialLink {
    /// Opens `port` at `baud`. Never called by tests.
    pub fn open(port: &str, baud: u32, two_stop_bits: bool) -> Result<SerialLink, serialport::Error> {
        use serialport::{DataBits, FlowControl, Parity, StopBits};
        let builder = serialport::new(crate::ports::open_path(port), baud)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(if two_stop_bits { StopBits::Two } else { StopBits::One })
            .flow_control(FlowControl::None)
            .timeout(READ_WAIT);
        let port = builder.open_native()?;
        use serialport::SerialPort;
        let _ = port.clear(serialport::ClearBuffer::All); // tcflush(TCIOFLUSH)
        Ok(SerialLink { port })
    }

    /// Opens a port used only for its RTS / DTR lines (PTT), with both lines low straight away.
    /// (On Linux and macOS the OS raises them for a moment on open; that can't be helped.)
    pub fn open_lines(port: &str, baud: u32) -> Result<SerialLink, serialport::Error> {
        let builder = serialport::new(crate::ports::open_path(port), baud)
            .flow_control(serialport::FlowControl::None)
            .dtr_on_open(false)
            .timeout(READ_WAIT);
        let port = builder.open_native()?;
        let mut link = SerialLink { port };
        let _ = Link::set_rts(&mut link, false);
        let _ = Link::set_dtr(&mut link, false);
        Ok(link)
    }
}

impl Link for SerialLink {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut self.port, bytes)
    }

    #[cfg(unix)]
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match io::Read::read(&mut self.port, buf) {
            Ok(n) => Ok(n),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Ok(0),
            Err(e) => Err(e),
        }
    }

    /// Windows serializes I/O on a (non-overlapped) port handle and its duplicates: a blocking
    /// ReadFile would hold up a PTT write for its whole wait. So wait for data by asking how much
    /// is there, and only read what has arrived (which returns at once).
    #[cfg(windows)]
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use serialport::SerialPort;
        let deadline = std::time::Instant::now() + READ_WAIT;
        loop {
            let ready = self.port.bytes_to_read().map_err(io::Error::from)?;
            if ready > 0 {
                let n = (ready as usize).min(buf.len());
                return match io::Read::read(&mut self.port, &mut buf[..n]) {
                    Ok(n) => Ok(n),
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(0),
                    Err(e) => Err(e),
                };
            }
            if std::time::Instant::now() >= deadline {
                return Ok(0);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        use serialport::SerialPort;
        self.port.clear(serialport::ClearBuffer::Input).map_err(io::Error::from)
    }

    fn set_rts(&mut self, on: bool) -> io::Result<()> {
        use serialport::SerialPort;
        self.port.write_request_to_send(on).map_err(io::Error::from)
    }

    fn set_dtr(&mut self, on: bool) -> io::Result<()> {
        use serialport::SerialPort;
        self.port.write_data_terminal_ready(on).map_err(io::Error::from)
    }

    fn try_clone(&self) -> io::Result<Box<dyn Link>> {
        let port = self.port.try_clone_native().map_err(io::Error::from)?;
        Ok(Box::new(SerialLink { port }))
    }

    #[cfg(unix)]
    fn raw_handle(&self) -> Option<i64> {
        use std::os::unix::io::AsRawFd;
        Some(self.port.as_raw_fd() as i64)
    }

    #[cfg(windows)]
    fn raw_handle(&self) -> Option<i64> {
        use std::os::windows::io::AsRawHandle;
        Some(self.port.as_raw_handle() as isize as i64)
    }
}

/// A TCP connection to Hamlib's rigctld (one QSO Studio started, or one already running).
pub struct TcpLink {
    stream: std::net::TcpStream,
}

impl TcpLink {
    /// Connects to `addr` ("host:port"), waiting up to `timeout`.
    pub fn connect(addr: &str, timeout: Duration) -> io::Result<TcpLink> {
        use std::net::ToSocketAddrs;
        let mut last = io::Error::new(io::ErrorKind::NotFound, format!("{addr} isn't a host:port"));
        for a in addr.to_socket_addrs()? {
            match std::net::TcpStream::connect_timeout(&a, timeout) {
                Ok(stream) => {
                    stream.set_nodelay(true)?;
                    stream.set_read_timeout(Some(READ_WAIT))?;
                    return Ok(TcpLink { stream });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

impl Link for TcpLink {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut self.stream, bytes)
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match io::Read::read(&mut self.stream, buf) {
            // A socket read of 0 is the other end closing (rigctld quit), not "nothing yet".
            Ok(0) => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "rigctld closed the connection")),
            Ok(n) => Ok(n),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Ok(0),
            Err(e) => Err(e),
        }
    }

    /// Reads and drops what has arrived. A short read timeout, not non-blocking mode: that is
    /// shared with the writing handle, whose writes would then fail when the buffer is full.
    fn clear_input(&mut self) -> io::Result<()> {
        self.stream.set_read_timeout(Some(Duration::from_millis(1)))?;
        let mut buf = [0u8; 512];
        let result = loop {
            match io::Read::read(&mut self.stream, &mut buf) {
                Ok(0) => break Err(io::Error::new(io::ErrorKind::UnexpectedEof, "rigctld closed the connection")),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        self.stream.set_read_timeout(Some(READ_WAIT))?;
        result
    }

    fn set_rts(&mut self, _on: bool) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no RTS line on a network connection"))
    }

    fn set_dtr(&mut self, _on: bool) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no DTR line on a network connection"))
    }

    fn try_clone(&self) -> io::Result<Box<dyn Link>> {
        Ok(Box::new(TcpLink { stream: self.stream.try_clone()? }))
    }

    #[cfg(unix)]
    fn raw_handle(&self) -> Option<i64> {
        use std::os::unix::io::AsRawFd;
        Some(self.stream.as_raw_fd() as i64)
    }

    #[cfg(windows)]
    fn raw_handle(&self) -> Option<i64> {
        use std::os::windows::io::AsRawSocket;
        Some(self.stream.as_raw_socket() as i64)
    }

    fn is_socket(&self) -> bool {
        true
    }
}
