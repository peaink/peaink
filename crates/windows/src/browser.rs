//! The browser sign-in's three Windows ports (dictation-core `chatgpt::browser`):
//!
//! - [`ExclusiveLoopback`]: the listener on `127.0.0.1:port` with `SO_EXCLUSIVEADDRUSE` set
//!   before `bind`, so no other program can bind the same port beside it (RFC 8252 Appendix B.3:
//!   "apps SHOULD set the SO_EXCLUSIVEADDRUSE socket option"). A port held by another program answers `WSAEADDRINUSE` or,
//!   when that program holds it exclusively, `WSAEACCES`; the core tries the next port on both.
//! - [`ShellOpen`]: `ShellExecuteW(…, "open", url, …)`, the person's default browser.
//! - [`SystemRandom`]: `BCryptGenRandom` with the system-preferred generator.

use dictation_core::chatgpt::browser::{Entropy, Loopback, OpenUrl};
use std::net::TcpListener;
use std::os::windows::io::FromRawSocket;
use windows_sys::Win32::Networking::WinSock::{bind, closesocket, listen, setsockopt, socket, WSAGetLastError, WSAStartup, AF_INET, INVALID_SOCKET, IN_ADDR, IN_ADDR_0, IPPROTO_TCP, SOCKADDR, SOCKADDR_IN, SOCK_STREAM, SOL_SOCKET, SOMAXCONN, SO_EXCLUSIVEADDRUSE, WSADATA};
use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows_sys::Win32::UI::Shell::ShellExecuteW;

pub struct ExclusiveLoopback;

fn wsa_error() -> std::io::Error {
    std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

impl Loopback for ExclusiveLoopback {
    fn bind(&self, port: u16) -> std::io::Result<TcpListener> {
        unsafe {
            // Winsock is reference-counted: a second WSAStartup beside std's own is harmless.
            let mut data: WSADATA = std::mem::zeroed();
            WSAStartup(0x0202, &mut data);
            let s = socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP);
            if s == INVALID_SOCKET {
                return Err(wsa_error());
            }
            let on: i32 = 1;
            let addr = SOCKADDR_IN { sin_family: AF_INET, sin_port: port.to_be(), sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes([127, 0, 0, 1]) } }, sin_zero: [0; 8] };
            let failed = setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, &on as *const i32 as *const u8, 4) != 0
                || bind(s, &addr as *const SOCKADDR_IN as *const SOCKADDR, std::mem::size_of::<SOCKADDR_IN>() as i32) != 0
                || listen(s, SOMAXCONN as i32) != 0;
            if failed {
                let e = wsa_error();
                closesocket(s);
                return Err(e);
            }
            Ok(TcpListener::from_raw_socket(s as u64))
        }
    }
}

pub struct ShellOpen;

impl OpenUrl for ShellOpen {
    fn open(&self, url: &str) -> Result<(), String> {
        let (verb, file) = (crate::window::wide("open"), crate::window::wide(url));
        // SW_SHOWNORMAL = 1. ShellExecuteW reports success as a value above 32.
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
        if r as usize > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecuteW returned {}", r as usize))
        }
    }
}

pub struct SystemRandom;

impl Entropy for SystemRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), String> {
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("BCryptGenRandom failed (NTSTATUS {status:#x})"))
        }
    }
}

// Run on Windows, and on Linux under Wine (inkwire/tool/windows-under-wine.sh, `moon run inkwire-windows:wine`).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loopback_listener_is_exclusive_and_accepts() {
        let a = ExclusiveLoopback.bind(0).expect("bind 127.0.0.1:0");
        let addr = a.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        // SO_EXCLUSIVEADDRUSE: nobody else gets the same port while we hold it.
        assert!(ExclusiveLoopback.bind(addr.port()).is_err(), "a second bind of {addr} must fail");
        let t = std::thread::spawn(move || std::net::TcpStream::connect(addr).map(|_| ()));
        let (_conn, peer) = a.accept().expect("accept");
        assert!(peer.ip().is_loopback());
        t.join().unwrap().expect("connect");
    }

    #[test]
    fn system_random_fills_and_does_not_repeat() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        SystemRandom.fill(&mut a).unwrap();
        SystemRandom.fill(&mut b).unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(a, b);
    }
}
