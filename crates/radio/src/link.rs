//! The byte link to the radio: a serial port in real life, an in-memory radio in tests. Ports the
//! serial-port half of Sources/App/Radio.swift (`open`, `closePort`, `sendLocked`, the reads in
//! `command`), with the `serialport` crate in place of Darwin's termios calls.

use std::io;
use std::time::Duration;

/// What the radio's link must do. Two handles to the same port are used: one (shared, under a
/// lock) for writes from any thread, so PTT never waits behind a poll; one owned by the CAT
/// thread for reading answers.
pub trait Link: Send {
    /// Writes the whole command.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Reads what has arrived, waiting up to about 0.1 s for something (Ok(0) if nothing came:
    /// the Swift code's VMIN 0, VTIME 1).
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Discards anything received but not read (tcflush TCIFLUSH).
    fn clear_input(&mut self) -> io::Result<()>;
    /// Sets the RTS line (PTT by RTS).
    fn set_rts(&mut self, on: bool) -> io::Result<()>;
    /// Sets the DTR line (PTT by DTR).
    fn set_dtr(&mut self, on: bool) -> io::Result<()>;
    /// A second handle to the same port.
    fn try_clone(&self) -> io::Result<Box<dyn Link>>;
    /// The OS handle (file descriptor, or Windows HANDLE), for the crash-time unkey.
    fn raw_handle(&self) -> Option<i64> {
        None
    }
}

/// Serial port settings for Yaesu CAT: 8 data bits, no parity, 2 stop bits (CSTOPB), no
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
    pub fn open(port: &str, baud: u32) -> Result<SerialLink, serialport::Error> {
        use serialport::{DataBits, FlowControl, Parity, StopBits};
        let builder = serialport::new(crate::ports::open_path(port), baud)
            .data_bits(DataBits::Eight)
            .parity(Parity::None)
            .stop_bits(StopBits::Two)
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
