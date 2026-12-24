//! Apply and verify a Cornix LP keymap over Rynk USB.
//!
//! Modes (first argument):
//! - `status` (default): connect, print protocol version, capabilities, and
//!   the current lock status.
//! - `unlock-boot`: poll the lock challenge every 150 ms while the user holds
//!   the challenge keys, then request a jump into the UF2 bootloader.
//! - `dump`: read back every key action for the reported geometry.
//! - `peripheral`: print capabilities, per-slot split peripheral status for
//!   slots 0..3, and the full connection status.
//!
//! ```text
//! cargo run -p rynk --example cornix_apply -- status
//! cargo run -p rynk --example cornix_apply -- unlock-boot
//! cargo run -p rynk --example cornix_apply -- dump
//! cargo run -p rynk --example cornix_apply -- peripheral
//! ```

use std::time::{Duration, Instant};

use embassy_futures::select::{Either, select};
use log::info;
use rynk::rmk_types::action::KeyAction;
use rynk::{Client, RynkDevice};
use rynk_usb::UsbDevice;

/// Bounds the handshake so a silent peer can't hang the tool.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// Lock challenge poll interval; the firmware expires an attempt ~500 ms after
/// the last poll.
const UNLOCK_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Maximum time to keep polling the lock challenge while waiting for the user.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(300);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp(None)
        .format_target(false)
        .init();

    let mode = std::env::args().nth(1).unwrap_or_else(|| "status".to_string());
    match mode.as_str() {
        "status" | "unlock-boot" | "dump" | "peripheral" => run(&mode).await,
        other => Err(format!("unknown mode {other:?}; use status (default), unlock-boot, dump, or peripheral").into()),
    }
}

async fn run(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    info!("discovering Rynk keyboard over USB…");
    let devices = UsbDevice::discover().await?;
    let count = devices.len();
    let device = devices
        .into_iter()
        .next()
        .ok_or("no Rynk keyboard found over USB")?;
    if count > 1 {
        info!("{count} keyboards found; connecting to {}", device.label());
    }
    info!("connecting over USB…");
    let (client, mut driver) = tokio::time::timeout(HANDSHAKE_TIMEOUT, device.connect())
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
        "unlock-boot" => {
            let outcome = match select(driver.run(&client), unlock_and_jump(&client)).await {
                Either::First(err) => Err(format!("link died before unlock: {err}").into()),
                Either::Second(res) => res,
            };
            // The bootloader jump has no reply: keep pumping the driver briefly
            // so the queued frame is written out before the process exits.
            if outcome.is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(1), driver.run(&client)).await;
            }
            outcome
        }
        _ => unreachable!(),
    }
}

async fn print_status(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let version = client.get_version().await?;
    let caps = client.get_capabilities().await?;
    let lock = client.get_lock_status().await?;
    info!("protocol v{}.{}", version.major, version.minor);
    info!(
        "capabilities: num_layers={} num_rows={} num_cols={} ble_enabled={}",
        caps.num_layers, caps.num_rows, caps.num_cols, caps.ble_enabled
    );
    info!("lock_status: {lock:?}");
    Ok(())
}

async fn print_peripheral(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let version = client.get_version().await?;
    let caps = client.get_capabilities().await?;
    info!("protocol v{}.{}", version.major, version.minor);
    info!("capabilities: {caps:?}");
    for slot in 0..3u8 {
        match client.get_peripheral_status(slot).await {
            Ok(status) => info!("peripheral slot {slot}: {status:?}"),
            Err(err) => info!("peripheral slot {slot}: error: {err}"),
        }
    }
    let connection = client.get_connection_status().await?;
    info!("connection_status: {connection:?}");
    Ok(())
}

async fn unlock_and_jump(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    loop {
        let status = client.unlock_poll().await?;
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
            client.bootloader_jump().await?;
            info!("bootloader_jump requested");
            return Ok(());
        }
        if start.elapsed() >= UNLOCK_TIMEOUT {
            let msg = format!(
                "unlock timed out after {} s waiting for challenge keys {:?}",
                UNLOCK_TIMEOUT.as_secs(),
                status.key_positions
            );
            eprintln!("UNLOCK TIMEOUT: {msg}");
            return Err(msg.into());
        }
        tokio::time::sleep(UNLOCK_POLL_INTERVAL).await;
    }
}

async fn dump_keymap(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let caps = client.get_capabilities().await?;
    println!(
        "keymap {} layers x {} rows x {} cols",
        caps.num_layers, caps.num_rows, caps.num_cols
    );
    for layer in 0..caps.num_layers {
        println!("LAYER {layer}");
        for row in 0..caps.num_rows {
            print!("  L{layer} r{row}:");
            for col in 0..caps.num_cols {
                let action: KeyAction = client.get_key(layer, row, col).await?;
                print!(" c{col}={action:?}");
            }
            println!();
        }
    }
    Ok(())
}
