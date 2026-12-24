//! Read-only keymap dump from a Rynk keyboard over BLE GATT.
//!
//! Discovers already-connected peripherals exposing the Rynk service, attaches
//! to `Toucan` (or the first Rynk keyboard), and prints the protocol version,
//! capabilities, and every key action. No setters are called.
//!
//! ```text
//! cargo run -p rynk --example dump_ble
//! ```

use std::time::Duration;

use embassy_futures::select::{Either, select};
use rynk::rmk_types::action::KeyAction;
use rynk::{Client, RynkDevice};
use rynk_ble::BleDevice;

/// Bounds the handshake so a silent peer can't hang the tool.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp(None)
        .format_target(false)
        .init();

    println!("discovering Rynk keyboards over BLE…");
    let devices = BleDevice::discover().await?;
    let labels: Vec<String> = devices.iter().map(|d| d.label()).collect();
    println!("discovered {} device(s): {labels:?}", devices.len());
    if devices.is_empty() {
        return Err("no Rynk keyboard found over BLE".into());
    }

    let mut devices = devices;
    let index = devices
        .iter()
        .position(|d| d.label().eq_ignore_ascii_case("Toucan"))
        .unwrap_or(0);
    let device = devices.swap_remove(index);
    if !device.label().eq_ignore_ascii_case("Toucan") {
        println!("Toucan not listed; falling back to {}", device.label());
    }
    println!("connecting to {} over BLE…", device.label());
    let (client, mut driver) = tokio::time::timeout(HANDSHAKE_TIMEOUT, device.connect())
        .await
        .map_err(|_| "handshake timed out over BLE")??;

    match select(driver.run(&client), dump_keymap(&client)).await {
        Either::First(err) => Err(format!("link died during dump: {err}").into()),
        Either::Second(res) => res,
    }
}

async fn dump_keymap(client: &Client) -> Result<(), Box<dyn std::error::Error>> {
    let version = client.get_version().await?;
    let caps = client.get_capabilities().await?;
    println!("protocol v{}.{}", version.major, version.minor);
    println!(
        "capabilities: num_layers={} num_rows={} num_cols={} ble_enabled={}",
        caps.num_layers, caps.num_rows, caps.num_cols, caps.ble_enabled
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
