//! Apply and verify a Cornix LP keymap over Rynk USB.
//!
//! Modes (first positional argument):
//! - `status` (default): connect, print protocol version, capabilities, and
//!   the current lock status.
//! - `unlock-boot`: poll the lock challenge every 150 ms while the user holds
//!   the challenge keys, then request a jump into the UF2 bootloader.
//! - `dump`: read back every key action for the reported geometry.
//! - `peripheral`: print capabilities, per-slot split peripheral status for
//!   slots 0..3, and the full connection status.
//!
//! Pass `--device <selector>` (or `-d <selector>`) matching a keyboard label or
//! USB device ID when multiple Rynk keyboards are connected.
//!
//! ```text
//! cargo run -p rynk --example cornix_apply -- status
//! cargo run -p rynk --example cornix_apply -- status --device Cornix
//! cargo run -p rynk --example cornix_apply -- unlock-boot
//! cargo run -p rynk --example cornix_apply -- dump
//! cargo run -p rynk --example cornix_apply -- peripheral
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use embassy_futures::select::{Either, select};
use log::info;
use rynk::io::{ErrorType, Write};
use rynk::rmk_types::action::KeyAction;
use rynk::{Client, RynkDevice, RynkHostError};
use rynk_usb::{UsbDevice, UsbReader, UsbWriter};
use tokio::sync::Notify;
use tokio::time::timeout;

/// Bounds the handshake so a silent peer can't hang the tool.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// Bounds individual request/response round trips and bootloader frame transmission.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Lock challenge poll interval; the firmware expires an attempt ~500 ms after
/// the last poll.
const UNLOCK_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Maximum time to keep polling the lock challenge while waiting for the user.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Default)]
struct BootJumpTracker {
    armed: AtomicBool,
    transmitted: AtomicBool,
    notify: Notify,
}

struct TrackedUsbDevice {
    inner: UsbDevice,
    tracker: Arc<BootJumpTracker>,
}

impl RynkDevice for TrackedUsbDevice {
    type Read = UsbReader;
    type Write = TrackedUsbWriter;

    fn label(&self) -> String {
        self.inner.label()
    }

    async fn open(self) -> Result<(Self::Read, Self::Write), RynkHostError> {
        let (reader, writer) = self.inner.open().await?;
        Ok((
            reader,
            TrackedUsbWriter {
                inner: writer,
                tracker: self.tracker,
                in_frame: false,
            },
        ))
    }
}

struct TrackedUsbWriter {
    inner: UsbWriter,
    tracker: Arc<BootJumpTracker>,
    in_frame: bool,
}

impl ErrorType for TrackedUsbWriter {
    type Error = std::io::Error;
}

impl Write for TrackedUsbWriter {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let n = self.inner.write(buf).await?;
        for &byte in &buf[..n] {
            if byte != 0 {
                self.in_frame = true;
            } else if self.in_frame {
                self.in_frame = false;
                if self.tracker.armed.load(Ordering::Acquire) {
                    self.tracker.transmitted.store(true, Ordering::Release);
                    self.tracker.notify.notify_one();
                }
            }
        }
        Ok(n)
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush().await
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp(None)
        .format_target(false)
        .init();

    let (mode, device_selector) = parse_args(std::env::args().skip(1))?;
    match mode.as_str() {
        "status" | "unlock-boot" | "dump" | "peripheral" => run(&mode, device_selector.as_deref()).await,
        other => Err(format!("unknown mode {other:?}; use status (default), unlock-boot, dump, or peripheral").into()),
    }
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<(String, Option<String>), Box<dyn std::error::Error>> {
    let mut mode: Option<String> = None;
    let mut selector: Option<String> = None;
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        if arg == "--device" || arg == "-d" {
            let value = iter.next().ok_or("--device requires a non-empty selector")?;
            if value.is_empty() {
                return Err("--device requires a non-empty selector".into());
            }
            if selector.replace(value).is_some() {
                return Err("--device specified more than once".into());
            }
        } else if let Some(value) = arg.strip_prefix("--device=") {
            if value.is_empty() {
                return Err("--device requires a non-empty selector".into());
            }
            if selector.replace(value.to_string()).is_some() {
                return Err("--device specified more than once".into());
            }
        } else if arg.starts_with('-') {
            return Err(format!("unknown option {arg:?}; expected --device <selector>").into());
        } else if mode.is_none() {
            mode = Some(arg);
        } else {
            return Err(format!("unexpected argument {arg:?}; pass --device <selector> to choose a keyboard").into());
        }
    }

    Ok((mode.unwrap_or_else(|| "status".to_string()), selector))
}

fn device_id_string(device: &UsbDevice) -> String {
    format!("{:?}", device.id())
}

fn inner_device_id(id: &str) -> Option<&str> {
    id.strip_prefix("DeviceId(")
        .and_then(|rest| rest.strip_suffix(')'))
        .map(|inner| inner.trim_matches('"'))
}

fn describe_device(device: &UsbDevice) -> String {
    format!("{:?} [{}]", device.label(), device_id_string(device))
}

fn describe_devices<'a>(devices: impl IntoIterator<Item = &'a UsbDevice>) -> String {
    let parts: Vec<String> = devices.into_iter().map(describe_device).collect();
    parts.join(", ")
}

fn select_device(mut devices: Vec<UsbDevice>, query: Option<&str>) -> Result<UsbDevice, Box<dyn std::error::Error>> {
    if devices.is_empty() {
        return Err("no Rynk keyboard found over USB".into());
    }

    let Some(query) = query else {
        if devices.len() > 1 {
            let listed = describe_devices(&devices);
            return Err(format!(
                "ambiguous device selection: {} Rynk keyboards found over USB ({listed}); pass --device <selector>",
                devices.len()
            )
            .into());
        }
        return Ok(devices.swap_remove(0));
    };

    let mut matched: Vec<usize> = devices
        .iter()
        .enumerate()
        .filter_map(|(idx, dev)| {
            let id = device_id_string(dev);
            let is_exact = dev.label() == query || id == query || inner_device_id(&id) == Some(query);
            is_exact.then_some(idx)
        })
        .collect();

    if matched.is_empty() {
        matched = devices
            .iter()
            .enumerate()
            .filter(|(_, dev)| dev.label().eq_ignore_ascii_case(query))
            .map(|(idx, _)| idx)
            .collect();
    }

    if matched.is_empty() {
        let needle = query.to_lowercase();
        matched = devices
            .iter()
            .enumerate()
            .filter(|(_, dev)| dev.label().to_lowercase().contains(&needle))
            .map(|(idx, _)| idx)
            .collect();
    }

    match matched.as_slice() {
        [] => {
            let listed = describe_devices(&devices);
            Err(format!("no Rynk keyboard matched --device {query:?}; connected keyboards: {listed}").into())
        }
        [idx] => Ok(devices.swap_remove(*idx)),
        indices => {
            let listed = describe_devices(indices.iter().map(|&idx| &devices[idx]));
            Err(format!(
                "ambiguous --device {query:?}: {} keyboards matched ({listed}); pass a unique device ID",
                indices.len()
            )
            .into())
        }
    }
}

async fn request_with_timeout<T>(
    op: &'static str,
    fut: impl Future<Output = Result<T, RynkHostError>>,
) -> Result<T, Box<dyn std::error::Error>> {
    match timeout(REQUEST_TIMEOUT, fut).await {
        Ok(res) => Ok(res?),
        Err(_) => Err(format!("{op} timed out after {} s", REQUEST_TIMEOUT.as_secs()).into()),
    }
}

async fn run(mode: &str, selector: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    info!("discovering Rynk keyboard over USB…");
    let devices = UsbDevice::discover().await?;
    let count = devices.len();
    let device = select_device(devices, selector)?;
    if count > 1 {
        info!(
            "{count} keyboards found; connecting to {} [{}]",
            device.label(),
            device_id_string(&device)
        );
    }
    info!("connecting over USB…");
    let tracker = Arc::new(BootJumpTracker::default());
    let tracked_device = TrackedUsbDevice {
        inner: device,
        tracker: Arc::clone(&tracker),
    };
    let (client, mut driver) = timeout(HANDSHAKE_TIMEOUT, tracked_device.connect())
        .await
        .map_err(|_| "handshake timed out over USB")??;

    match mode {
        "status" => match select(driver.run(&client), print_status(&client)).await {
            Either::First(err) => Err(format!("link died during status: {err}").into()),
            Either::Second(res) => res,
        },
        "dump" => match select(driver.run(&client), dump_keymap(&client)).await {
            Either::First(err) => Err(format!("link died during dump: {err}").into()),
            Either::Second(res) => res,
        },
        "peripheral" => match select(driver.run(&client), print_peripheral(&client)).await {
            Either::First(err) => Err(format!("link died during peripheral status: {err}").into()),
            Either::Second(res) => res,
        },
        "unlock-boot" => match select(driver.run(&client), unlock_and_jump(&client, &tracker)).await {
            Either::First(_err) if tracker.transmitted.load(Ordering::Acquire) => Ok(()),
            Either::First(err) if tracker.armed.load(Ordering::Acquire) => {
                Err(format!("link died before bootloader_jump was transmitted: {err}").into())
            }
            Either::First(err) => Err(format!("link died before unlock: {err}").into()),
            Either::Second(res) => res,
        },
        _ => unreachable!(),
    }
}

async fn print_status(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let version = request_with_timeout("get_version", client.get_version()).await?;
    let caps = request_with_timeout("get_capabilities", client.get_capabilities()).await?;
    let lock = request_with_timeout("get_lock_status", client.get_lock_status()).await?;
    info!("protocol v{}.{}", version.major, version.minor);
    info!(
        "capabilities: num_layers={} num_rows={} num_cols={} ble_enabled={}",
        caps.num_layers, caps.num_rows, caps.num_cols, caps.ble_enabled
    );
    info!("lock_status: {lock:?}");
    Ok(())
}

async fn print_peripheral(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let version = request_with_timeout("get_version", client.get_version()).await?;
    let caps = request_with_timeout("get_capabilities", client.get_capabilities()).await?;
    info!("protocol v{}.{}", version.major, version.minor);
    info!("capabilities: {caps:?}");
    for slot in 0..3u8 {
        let status = match timeout(REQUEST_TIMEOUT, client.get_peripheral_status(slot)).await {
            Ok(res) => res,
            Err(_) => {
                return Err(format!(
                    "get_peripheral_status({slot}) timed out after {} s",
                    REQUEST_TIMEOUT.as_secs()
                )
                .into());
            }
        };
        match status {
            Ok(status) => info!("peripheral slot {slot}: {status:?}"),
            Err(err) => info!("peripheral slot {slot}: error: {err}"),
        }
    }
    let connection = request_with_timeout("get_connection_status", client.get_connection_status()).await?;
    info!("connection_status: {connection:?}");
    Ok(())
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    let rem = deadline.checked_duration_since(Instant::now())?;
    (!rem.is_zero()).then_some(rem)
}

fn unlock_timeout_error(key_positions: Option<&impl std::fmt::Debug>) -> Box<dyn std::error::Error> {
    let msg = match key_positions {
        Some(keys) => format!(
            "unlock timed out after {} s waiting for challenge keys {keys:?}",
            UNLOCK_TIMEOUT.as_secs()
        ),
        None => format!("unlock timed out after {} s", UNLOCK_TIMEOUT.as_secs()),
    };
    eprintln!("UNLOCK TIMEOUT: {msg}");
    msg.into()
}

async fn unlock_and_jump(client: &Client, tracker: &BootJumpTracker) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let deadline = start + UNLOCK_TIMEOUT;
    let mut last_key_positions = None;
    loop {
        let Some(remaining) = remaining_until(deadline) else {
            return Err(unlock_timeout_error(last_key_positions.as_ref()));
        };
        let unlock_bound = remaining <= REQUEST_TIMEOUT;
        let status = match timeout(REQUEST_TIMEOUT.min(remaining), client.unlock_poll()).await {
            Ok(res) => res?,
            Err(_) if unlock_bound || Instant::now() >= deadline => {
                return Err(unlock_timeout_error(last_key_positions.as_ref()));
            }
            Err(_) => {
                return Err(format!("unlock_poll timed out after {} s", REQUEST_TIMEOUT.as_secs()).into());
            }
        };
        info!(
            "lock_status: locked={} unlocking={} remaining_keys={} key_positions={:?} elapsed_ms={}",
            status.locked,
            status.unlocking,
            status.remaining_keys,
            status.key_positions,
            start.elapsed().as_millis()
        );
        if !status.locked {
            println!("UNLOCKED");
            tracker.armed.store(true, Ordering::Release);
            let jump = timeout(REQUEST_TIMEOUT, async {
                client.bootloader_jump().await?;
                info!("bootloader_jump requested");
                while !tracker.transmitted.load(Ordering::Acquire) {
                    let notified = tracker.notify.notified();
                    if tracker.transmitted.load(Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
                Ok::<(), RynkHostError>(())
            })
            .await;
            match jump {
                Ok(res) => res?,
                Err(_) => {
                    return Err(format!(
                        "bootloader_jump timed out after {} s before frame was transmitted",
                        REQUEST_TIMEOUT.as_secs()
                    )
                    .into());
                }
            }
            return Ok(());
        }
        last_key_positions = Some(status.key_positions);
        let Some(remaining) = remaining_until(deadline) else {
            return Err(unlock_timeout_error(last_key_positions.as_ref()));
        };
        tokio::time::sleep(UNLOCK_POLL_INTERVAL.min(remaining)).await;
    }
}

async fn dump_keymap(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let caps = request_with_timeout("get_capabilities", client.get_capabilities()).await?;
    println!(
        "keymap {} layers x {} rows x {} cols",
        caps.num_layers, caps.num_rows, caps.num_cols
    );
    for layer in 0..caps.num_layers {
        println!("LAYER {layer}");
        for row in 0..caps.num_rows {
            print!("  L{layer} r{row}:");
            for col in 0..caps.num_cols {
                let action: KeyAction = request_with_timeout("get_key", client.get_key(layer, row, col)).await?;
                print!(" c{col}={action:?}");
            }
            println!();
        }
    }
    Ok(())
}
