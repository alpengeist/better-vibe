//! Native Windows Bluetooth Classic SPP (RFCOMM) transport for the Ulanzi AU05 Vibe Key.
//!
//! Connects directly via Winsock2 `AF_BTH` / `BTHPROTO_RFCOMM` without needing a COM port.

use std::ffi::OsString;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use tracing::{debug, info, trace, warn};
use windows_sys::core::GUID;
use windows_sys::Win32::Devices::Bluetooth::{
    BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindFirstRadio,
    BluetoothFindNextDevice, BluetoothFindRadioClose, BluetoothGetDeviceInfo,
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BLUETOOTH_FIND_RADIO_PARAMS,
};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Networking::WinSock::{
    closesocket, connect, getsockopt, ioctlsocket, recv, select, send, shutdown, socket,
    WSACleanup, WSAGetLastError, WSAStartup, FD_SET, FIONBIO, INVALID_SOCKET, SD_BOTH,
    SOCKET, SOCKET_ERROR, SOCK_STREAM, SOL_SOCKET, SO_ERROR, TIMEVAL, WSAEWOULDBLOCK, WSADATA,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::protocol::{
    build_auth_request, build_get_sleep_time, build_get_standby_time, build_get_version,
    build_heartbeat, build_set_button_shortcut, build_set_hooks_mode, build_set_led_brightness,
    build_set_led_mode, build_set_led_work_type, build_set_sleep_time, build_set_standby_time,
    build_wake, fallback_shortcuts, noop_shortcuts, parse_frame, verify_auth_response,
    IncomingEvent,
};
use crate::tea::{decrypt_frame, encrypt_frame, FRAME_LEN};

/// `AF_BTH` and `BTHPROTO_RFCOMM` from `ws2bth.h`.
const AF_BTH: u16 = 32;
const BTHPROTO_RFCOMM: i32 = 3;

/// Standard Bluetooth Serial Port Profile (SPP) UUID `{00001101-0000-1000-8000-00805F9B34FB}`.
const SPP_SERVICE_CLASS_ID: GUID = GUID {
    data1: 0x0000_1101,
    data2: 0x0000,
    data3: 0x1000,
    data4: [0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB],
};

/// `SOCKADDR_BTH` from `ws2bth.h` — MUST be packed to exactly 30 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct SockAddrBth {
    address_family: u16,
    bt_addr: u64,
    service_class_id: GUID,
    port: u32,
}

const _: () = assert!(size_of::<SockAddrBth>() == 30);

const PARTIAL_FRAME_TIMEOUT: Duration = Duration::from_millis(200);
const SEND_TIMEOUT: Duration = Duration::from_millis(1000);
const CONNECT_TIMEOUT_MS: u32 = 5000;

/// `IOCTL_BTH_DISCONNECT_DEVICE` = `CTL_CODE(FILE_DEVICE_BLUETOOTH=0x41, 0x03, METHOD_BUFFERED=0, FILE_ANY_ACCESS=0)`.
const IOCTL_BTH_DISCONNECT_DEVICE: u32 = 0x0041_000C;

static WSA_REFCOUNT: Mutex<usize> = Mutex::new(0);
static CHALLENGE_COUNTER: AtomicU64 = AtomicU64::new(1);

struct WsaGuard;

impl WsaGuard {
    fn acquire() -> Result<Self> {
        let mut count = WSA_REFCOUNT.lock().unwrap();
        if *count == 0 {
            let mut data: WSADATA = unsafe { zeroed() };
            let rc = unsafe { WSAStartup(0x0202, &mut data) };
            if rc != 0 {
                bail!("WSAStartup failed with error {rc}");
            }
        }
        *count += 1;
        Ok(Self)
    }
}

impl Drop for WsaGuard {
    fn drop(&mut self) {
        let mut count = WSA_REFCOUNT.lock().unwrap();
        if *count > 0 {
            *count -= 1;
            if *count == 0 {
                unsafe {
                    WSACleanup();
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct BtDeviceInfo {
    pub name: String,
    pub mac: u64,
    pub connected: bool,
    pub remembered: bool,
}

impl BtDeviceInfo {
    pub fn mac_hex(&self) -> String {
        format!("{:012X}", self.mac)
    }
}

/// Parses a Bluetooth MAC address from formats like `"A4C1382DE3AF"` or `"A4:C1:38:2D:E3:AF"`.
pub fn parse_mac(s: &str) -> Result<u64> {
    let cleaned: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' ' | '.'))
        .collect();
    if cleaned.len() != 12 {
        bail!("invalid Bluetooth MAC '{s}': expected 12 hex digits");
    }
    u64::from_str_radix(&cleaned, 16).with_context(|| format!("invalid hex in MAC '{s}'"))
}

/// Formats a `u64` Bluetooth address as uppercase 12-hex digits.
pub fn format_mac(mac: u64) -> String {
    format!("{mac:012X}")
}

/// Discovers paired/connected Bluetooth devices matching `"Vibe Key"` or `"AU05"`.
pub fn discover_vibekey() -> Result<Vec<BtDeviceInfo>> {
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: 0,
        fReturnRemembered: 1,
        fReturnUnknown: 0,
        fReturnConnected: 1,
        fIssueInquiry: 0,
        cTimeoutMultiplier: 0,
        hRadio: null_mut(),
    };

    let mut info: BLUETOOTH_DEVICE_INFO = unsafe { zeroed() };
    info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;

    let mut results = Vec::new();
    let handle = unsafe { BluetoothFindFirstDevice(&params, &mut info) };
    if handle.is_null() {
        return Ok(results);
    }

    loop {
        let name = utf16_array_to_string(&info.szName);
        let lower = name.to_ascii_lowercase();
        if lower.contains("vibe key") || lower.contains("au05") {
            let mac = unsafe { info.Address.Anonymous.ullLong };
            results.push(BtDeviceInfo {
                name,
                mac,
                connected: info.fConnected != 0,
                remembered: info.fRemembered != 0,
            });
        }

        let ok = unsafe { BluetoothFindNextDevice(handle, &mut info) };
        if ok == 0 {
            break;
        }
    }

    unsafe {
        BluetoothFindDeviceClose(handle);
    }

    Ok(results)
}

/// Returns `true` if Windows reports an active Bluetooth ACL link for `mac`.
pub fn is_device_connected(mac: u64) -> bool {
    let mut info: BLUETOOTH_DEVICE_INFO = unsafe { zeroed() };
    info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>() as u32;
    info.Address.Anonymous.ullLong = mac;
    let rc = unsafe { BluetoothGetDeviceInfo(null_mut(), &mut info) };
    rc == 0 && info.fConnected != 0
}

/// Requests Windows to drop the Bluetooth ACL link for `mac` using `IOCTL_BTH_DISCONNECT_DEVICE`.
pub fn disconnect_acl(mac: u64) -> Result<()> {
    let params = BLUETOOTH_FIND_RADIO_PARAMS {
        dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
    };
    let mut h_radio = null_mut();
    let h_find = unsafe { BluetoothFindFirstRadio(&params, &mut h_radio) };
    if h_find.is_null() {
        bail!("BluetoothFindFirstRadio failed: no local Bluetooth radio handle");
    }
    unsafe {
        BluetoothFindRadioClose(h_find);
    }
    if h_radio.is_null() {
        bail!("BluetoothFindFirstRadio returned null radio handle");
    }

    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            h_radio,
            IOCTL_BTH_DISCONNECT_DEVICE,
            &mac as *const u64 as *const _,
            size_of::<u64>() as u32,
            null_mut(),
            0,
            &mut bytes_returned,
            null_mut(),
        )
    };
    unsafe {
        CloseHandle(h_radio);
    }

    if ok == 0 {
        let err = std::io::Error::last_os_error();
        bail!(
            "IOCTL_BTH_DISCONNECT_DEVICE failed for {}: {err}",
            format_mac(mac)
        );
    }
    Ok(())
}

/// Drops the ACL link for `mac` and waits up to `wait_ms` for the Vibe Key to drop and reconnect.
pub fn reset_acl_and_wait_reconnect(mac: u64, wait_ms: u64) -> Result<()> {
    disconnect_acl(mac)?;
    let start = Instant::now();
    let deadline = start + Duration::from_millis(wait_ms);
    let mut saw_drop = false;

    while Instant::now() < deadline {
        let conn = is_device_connected(mac);
        if !conn {
            saw_drop = true;
        } else if saw_drop && conn {
            debug!(
                mac = %format_mac(mac),
                elapsed_ms = start.elapsed().as_millis() as u64,
                "ACL link reconnected"
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }

    if saw_drop {
        bail!(
            "ACL link for {} dropped but did not reconnect within {wait_ms}ms",
            format_mac(mac)
        );
    }
    bail!(
        "ACL link for {} did not drop within {wait_ms}ms after disconnect request",
        format_mac(mac)
    )
}

fn utf16_array_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end])
        .to_string_lossy()
        .into_owned()
}

fn make_fd_set(sock: SOCKET) -> FD_SET {
    let mut set: FD_SET = unsafe { zeroed() };
    set.fd_count = 1;
    set.fd_array[0] = sock;
    set
}

fn duration_to_timeval(d: Duration) -> TIMEVAL {
    TIMEVAL {
        tv_sec: d.as_secs() as i32,
        tv_usec: d.subsec_micros() as i32,
    }
}

fn next_challenge() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let ctr = CHALLENGE_COUNTER.fetch_add(1, Ordering::Relaxed) as u32;
    let raw = nanos.wrapping_mul(0x9E37_79B1) ^ ctr.wrapping_mul(0x85EB_CA6B);
    let masked = raw & 0x7FFF_FFFF;
    if masked == 0 {
        1
    } else {
        masked
    }
}

pub struct SppClient {
    _wsa: WsaGuard,
    sock: SOCKET,
    mac: u64,
    rx_buf: [u8; FRAME_LEN],
    rx_len: usize,
    rx_started: Option<Instant>,
}

impl SppClient {
    /// Connects to the Vibe Key over Bluetooth Classic RFCOMM (SPP).
    pub fn connect(mac: u64, timeout_ms: u32) -> Result<Self> {
        let wsa = WsaGuard::acquire()?;
        let sock = unsafe { socket(AF_BTH as i32, SOCK_STREAM, BTHPROTO_RFCOMM) };
        if sock == INVALID_SOCKET {
            let err = unsafe { WSAGetLastError() };
            bail!("socket(AF_BTH, SOCK_STREAM, BTHPROTO_RFCOMM) failed (WSA error {err})");
        }

        let mut client = Self {
            _wsa: wsa,
            sock,
            mac,
            rx_buf: [0u8; FRAME_LEN],
            rx_len: 0,
            rx_started: None,
        };

        let mut non_blocking: u32 = 1;
        if unsafe { ioctlsocket(sock, FIONBIO, &mut non_blocking) } == SOCKET_ERROR {
            let err = unsafe { WSAGetLastError() };
            bail!("ioctlsocket(FIONBIO) failed (WSA error {err})");
        }

        let addr = SockAddrBth {
            address_family: AF_BTH,
            bt_addr: mac,
            service_class_id: SPP_SERVICE_CLASS_ID,
            port: 0,
        };

        let rc = unsafe {
            connect(
                sock,
                &addr as *const SockAddrBth as *const _,
                size_of::<SockAddrBth>() as i32,
            )
        };

        if rc == SOCKET_ERROR {
            let err = unsafe { WSAGetLastError() };
            if err != WSAEWOULDBLOCK {
                bail!(
                    "RFCOMM connect to {} failed immediately (WSA error {err})",
                    format_mac(mac)
                );
            }

            let mut write_fds = make_fd_set(sock);
            let mut err_fds = make_fd_set(sock);
            let tv = duration_to_timeval(Duration::from_millis(timeout_ms as u64));
            let sel = unsafe { select(0, null_mut(), &mut write_fds, &mut err_fds, &tv) };
            if sel == 0 {
                bail!(
                    "RFCOMM connect to {} timed out after {timeout_ms}ms (device may be asleep or out of range)",
                    format_mac(mac)
                );
            }
            if sel == SOCKET_ERROR {
                let serr = unsafe { WSAGetLastError() };
                bail!("select() during connect failed (WSA error {serr})");
            }

            let mut so_err: i32 = 0;
            let mut opt_len: i32 = size_of::<i32>() as i32;
            unsafe {
                getsockopt(
                    sock,
                    SOL_SOCKET,
                    SO_ERROR,
                    &mut so_err as *mut i32 as *mut u8,
                    &mut opt_len,
                );
            }
            if so_err != 0 {
                bail!(
                    "RFCOMM connect to {} rejected (SO_ERROR={so_err})",
                    format_mac(mac)
                );
            }
        }

        // Restore blocking mode to match Ulanzi_Studio.dll (0x1800533e2).
        // send_frame/recv_frame still gate on select() for timeouts.
        let mut blocking: u32 = 0;
        let _ = unsafe { ioctlsocket(sock, FIONBIO, &mut blocking) };

        // Prevent `client` drop error — connect succeeded.
        client.mac = mac;
        Ok(client)
    }

    /// Connects to `mac`, automatically performing a software Bluetooth ACL reset
    /// if the initial RFCOMM connect times out while the ACL link is already active.
    pub fn connect_with_recovery(mac: u64) -> Result<Self> {
        match Self::connect(mac, 2500) {
            Ok(client) => Ok(client),
            Err(first_err) => {
                if !is_device_connected(mac) {
                    return Err(first_err);
                }
                info!(
                    mac = %format_mac(mac),
                    "RFCOMM timed out while ACL is active; triggering software Bluetooth ACL reset..."
                );
                reset_acl_and_wait_reconnect(mac, 8000)?;
                Self::connect(mac, CONNECT_TIMEOUT_MS)
            }
        }
    }

    #[allow(dead_code)]
    pub fn connect_default(mac: u64) -> Result<Self> {
        Self::connect(mac, CONNECT_TIMEOUT_MS)
    }

    #[allow(dead_code)]
    pub fn mac(&self) -> u64 {
        self.mac
    }

    /// TEA-encrypts and sends a 64-byte plaintext frame.
    pub fn send_frame(&mut self, plain: &[u8; FRAME_LEN]) -> Result<()> {
        let mut wire = *plain;
        encrypt_frame(&mut wire);
        trace!(tx = %crate::protocol::format_hex(&plain[..16]), "SPP TX");

        let start = Instant::now();
        let mut sent = 0usize;
        while sent < FRAME_LEN {
            let elapsed = start.elapsed();
            if elapsed >= SEND_TIMEOUT {
                bail!("SPP send timeout (sent {sent}/{FRAME_LEN} bytes)");
            }
            let remaining = SEND_TIMEOUT - elapsed;
            let mut write_fds = make_fd_set(self.sock);
            let tv = duration_to_timeval(remaining);
            let sel = unsafe { select(0, null_mut(), &mut write_fds, null_mut(), &tv) };
            if sel <= 0 {
                let err = unsafe { WSAGetLastError() };
                bail!("select() during send failed (sel={sel}, WSA error {err})");
            }

            let n = unsafe {
                send(
                    self.sock,
                    wire[sent..].as_ptr(),
                    (FRAME_LEN - sent) as i32,
                    0,
                )
            };
            if n <= 0 {
                let err = unsafe { WSAGetLastError() };
                bail!("send() failed (n={n}, WSA error {err}, sent={sent})");
            }
            sent += n as usize;
        }
        Ok(())
    }

    /// Receives and TEA-decrypts one 64-byte frame, waiting up to `timeout_ms`.
    /// Returns `Ok(None)` on timeout, `Err` on disconnect or socket error.
    pub fn recv_frame(&mut self, timeout_ms: u32) -> Result<Option<[u8; FRAME_LEN]>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);

        loop {
            if self.rx_len > 0 {
                if let Some(started) = self.rx_started {
                    if started.elapsed() > PARTIAL_FRAME_TIMEOUT {
                        warn!(len = self.rx_len, "dropping stale partial SPP frame");
                        self.rx_len = 0;
                        self.rx_started = None;
                    }
                }
            }

            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let remaining = deadline - now;

            let mut read_fds = make_fd_set(self.sock);
            let tv = duration_to_timeval(remaining);
            let sel = unsafe { select(0, &mut read_fds, null_mut(), null_mut(), &tv) };
            if sel == 0 {
                return Ok(None);
            }
            if sel == SOCKET_ERROR {
                let err = unsafe { WSAGetLastError() };
                bail!("select() during recv failed (WSA error {err})");
            }

            let space = FRAME_LEN - self.rx_len;
            let n = unsafe { recv(self.sock, self.rx_buf[self.rx_len..].as_mut_ptr(), space as i32, 0) };
            if n == 0 {
                bail!("SPP peer closed connection");
            }
            if n < 0 {
                let err = unsafe { WSAGetLastError() };
                if err == WSAEWOULDBLOCK {
                    continue;
                }
                bail!("recv() failed (WSA error {err})");
            }

            self.rx_len += n as usize;
            self.rx_started = Some(Instant::now());

            if self.rx_len == FRAME_LEN {
                let mut frame = self.rx_buf;
                self.rx_len = 0;
                self.rx_started = None;
                decrypt_frame(&mut frame);
                trace!(rx = %crate::protocol::format_hex(&frame[..16]), "SPP RX");
                return Ok(Some(frame));
            }
        }
    }

    /// Runs the mandatory auth handshake so the device enables `deviceKeyEvent` reports.
    pub fn authenticate(&mut self, timeout_ms: u32) -> Result<()> {
        let challenge = next_challenge();
        let req = build_auth_request(challenge);
        debug!(challenge = format!("0x{challenge:08x}"), "sending SPP auth request");
        self.send_frame(&req)?;

        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        while Instant::now() < deadline {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(250) as u32;
            if rem == 0 {
                break;
            }
            let Some(frame) = self.recv_frame(rem)? else {
                continue;
            };
            match parse_frame(&frame) {
                IncomingEvent::AuthResponse { index, code } => {
                    verify_auth_response(challenge, index, code)
                        .map_err(|e| anyhow!("SPP auth failed: {e}"))?;
                    debug!(index, "SPP auth ok");
                    return Ok(());
                }
                other => {
                    debug!(event = ?other, "ignoring non-auth frame during handshake");
                }
            }
        }
        bail!("SPP auth timed out waiting for response after {timeout_ms}ms")
    }

    /// Sends the SDK wake prefix followed by a command frame.
    pub fn send_command_with_wake(&mut self, plain: &[u8; FRAME_LEN]) -> Result<()> {
        let wake = build_wake();
        self.send_frame(&wake)?;
        thread::sleep(Duration::from_millis(10));
        self.send_frame(plain)?;
        Ok(())
    }

    pub fn send_heartbeat(&mut self) -> Result<()> {
        self.send_frame(&build_heartbeat())
    }

    pub fn request_version(&mut self) -> Result<()> {
        self.send_frame(&build_get_version())
    }

    pub fn request_standby_time(&mut self) -> Result<()> {
        self.send_frame(&build_get_standby_time())
    }

    pub fn request_sleep_time(&mut self) -> Result<()> {
        self.send_frame(&build_get_sleep_time())
    }

    #[allow(dead_code)]
    pub fn set_hooks_mode(&mut self, mode: u8) -> Result<()> {
        self.send_command_with_wake(&build_set_hooks_mode(mode))
    }

    pub fn set_led_mode(&mut self, mode: u8) -> Result<()> {
        self.send_command_with_wake(&build_set_led_mode(mode))
    }

    pub fn set_led_brightness(&mut self, level: u8) -> Result<()> {
        self.send_command_with_wake(&build_set_led_brightness(level.min(7)))
    }

    pub fn set_led_work_type(&mut self, slot: u8, work_type: u8) -> Result<()> {
        self.send_command_with_wake(&build_set_led_work_type(slot, work_type))
    }

    pub fn set_button_shortcut(&mut self, idx: u8, event_type: u8, entries: &[(u8, u8)]) -> Result<()> {
        self.send_command_with_wake(&build_set_button_shortcut(idx, event_type, entries))
    }

    pub fn set_standby_secs(&mut self, secs: u32) -> Result<()> {
        self.send_command_with_wake(&build_set_standby_time(secs))
    }

    pub fn set_sleep_secs(&mut self, secs: u32) -> Result<()> {
        self.send_command_with_wake(&build_set_sleep_time(secs))
    }

    /// Writes harmless `F19`..=`F24` bindings to all 6 onboard slots to suppress BT HID leaks.
    pub fn apply_hid_suppression(&mut self) -> Result<()> {
        for (idx, entries) in noop_shortcuts() {
            self.set_button_shortcut(idx, 0, &entries)?;
            thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }

    /// Restores sane offline fallback bindings (`F13`, `Enter`, `Esc`, `Shift+Tab`, wheel).
    pub fn restore_offline_fallback(&mut self) -> Result<()> {
        for (idx, entries) in fallback_shortcuts() {
            self.set_button_shortcut(idx, 0, &entries)?;
            thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }
}

impl Drop for SppClient {
    fn drop(&mut self) {
        if self.sock != INVALID_SOCKET {
            unsafe {
                shutdown(self.sock, SD_BOTH);
                closesocket(self.sock);
            }
            self.sock = INVALID_SOCKET;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_and_sockaddr_constants() {
        assert_eq!(IOCTL_BTH_DISCONNECT_DEVICE, 0x0041_000C);
        assert_eq!(size_of::<SockAddrBth>(), 30);
    }
}
