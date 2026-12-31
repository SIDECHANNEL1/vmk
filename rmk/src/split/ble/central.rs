use core::cell::Cell;
use core::pin::Pin;

#[cfg(feature = "subrating")]
use bt_hci::cmd::le::LeSubrateRequest;
use bt_hci::cmd::le::{LeReadLocalSupportedFeatures, LeReadPhy, LeSetPhy};
use bt_hci::controller::{ControllerCmdAsync, ControllerCmdSync};
use bt_hci::param::{LeAdvEventKind, Status};
use embassy_futures::select::{Either, Either3, select, select_slice, select3};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use trouble_host::prelude::*;

use super::GattSplitMessage;
use crate::ble::adv::{Adv, AdvFormat};
use crate::ble::scan::{SPLIT_CENTRAL_SCAN_WINDOW, connect, scan_config, start_scan};
use crate::ble::{CentralCmds, update_ble_phy, update_conn_params, wait_for_stack_started};
use crate::event::{ClearPeerEvent, EventSubscriber, SleepStateEvent, SubscribableEvent};
use crate::sleep::report_activity;
use crate::split::ble::PeerAddress;
use crate::split::driver::{
    PeripheralManager, SplitDriverError, SplitReader, SplitWriter, release_peripheral_keys, set_peripheral_connected,
};
use crate::split::{PeripheralMatrixConfig, SPLIT_MESSAGE_MAX_SIZE, SplitMessage};
use crate::storage::{StorageItem, StorageKey, StorageValue, read, store_unchecked};

static PERIPHERAL_FOUND: Signal<crate::RawMutex, (u8, BdAddr, AdvFormat)> = Signal::new();
static WATCHED_PENDING: BlockingMutex<crate::RawMutex, Cell<[Option<Address>; crate::NUM_SPLIT_PERIPHERALS]>> =
    BlockingMutex::new(Cell::new([None; crate::NUM_SPLIT_PERIPHERALS]));
static PENDING_ADV_SEEN: Signal<crate::RawMutex, ([u8; 6], u8, AdvFormat)> = Signal::new();
static PEER_CLEARED: BlockingMutex<crate::RawMutex, Cell<[bool; crate::NUM_SPLIT_PERIPHERALS]>> =
    BlockingMutex::new(Cell::new([false; crate::NUM_SPLIT_PERIPHERALS]));

pub(crate) fn mark_peers_cleared() {
    PEER_CLEARED.lock(|cleared| cleared.set([true; crate::NUM_SPLIT_PERIPHERALS]));
}

fn take_peer_cleared(id: usize) -> bool {
    PEER_CLEARED.lock(|cleared| {
        let mut flags = cleared.get();
        let mut was_cleared = false;
        if let Some(slot) = flags.get_mut(id) {
            was_cleared = *slot;
            *slot = false;
            cleared.set(flags);
        }
        was_cleared
    })
}

type ClearPeerSub = <ClearPeerEvent as SubscribableEvent>::Subscriber;

async fn wait_clear_peer(sub: &mut Option<ClearPeerSub>) {
    if let Some(sub) = sub.as_mut() {
        sub.next_event().await;
    } else {
        core::future::pending::<()>().await;
    }
}

fn poll_pending_clear_peer(sub: &mut Option<ClearPeerSub>) -> bool {
    let mut seen = false;
    if let Some(sub) = sub.as_mut() {
        while sub.try_next_message_pure().is_some() {
            seen = true;
        }
    }
    seen
}

fn reconcile_clear_peer<const N: usize>(
    peripheral_slots: &mut [SlotState; N],
    pending_clear: &mut [bool; N],
    defer_verified: &mut bool,
) -> heapless::Vec<u8, N> {
    let mut cleared_ids = heapless::Vec::new();
    let pairs = peripheral_slots.iter_mut().zip(pending_clear);
    for (id, (slot, cleared)) in pairs.enumerate() {
        if !matches!(slot, SlotState::Connected { .. }) && *cleared {
            *cleared = false;
            *defer_verified = false;
            *slot = SlotState::NoAddr;
            let _ = cleared_ids.push(id as u8);
        }
    }
    cleared_ids
}

struct WatchedPendingGuard;

impl Drop for WatchedPendingGuard {
    fn drop(&mut self) {
        WATCHED_PENDING.lock(|watched| watched.set([None; crate::NUM_SPLIT_PERIPHERALS]));
    }
}

fn set_watched_pending(targets: &[Address]) -> WatchedPendingGuard {
    let mut slots = [None; crate::NUM_SPLIT_PERIPHERALS];
    for (slot, &target) in slots.iter_mut().zip(targets) {
        *slot = Some(target);
    }
    WATCHED_PENDING.lock(|watched| watched.set(slots));
    WatchedPendingGuard
}

fn has_watched_pending() -> bool {
    WATCHED_PENDING.lock(|watched| watched.get().iter().any(Option::is_some))
}

fn is_watched_pending(address: Address) -> bool {
    WATCHED_PENDING.lock(|watched| watched.get().contains(&Some(address)))
}

/// One peripheral slot's link: the connection and the wire format it speaks.
type PeripheralLink<'a> = (Connection<'a, DefaultPacketPool>, AdvFormat);

fn format_label(format: AdvFormat) -> &'static str {
    match format {
        AdvFormat::Current => "current",
        AdvFormat::Legacy => "legacy",
    }
}

/// One peripheral link's lifecycle, owned by [`scan_and_connect_peripherals`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    /// Unknown address: discover the peripheral by scanning.
    NoAddr,
    /// Known address without a live session: verify its advertised format if needed,
    /// then connect the peripheral.
    Disconnected {
        addr: [u8; 6],
        format: AdvFormat,
        format_verified: bool,
    },
    /// The link is up and handed to the slot's session task.
    Connected { addr: [u8; 6], format: AdvFormat },
}

/// Why an active peripheral session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionEnd {
    /// Normal runtime link drop: keep the verified peer format and reconnect directly.
    Disconnected,
    /// Bond/authentication rejection or GATT service/characteristic discovery failure:
    /// re-verify the peripheral's advertised format via passive scan.
    ReverifyFormat,
}

fn slot_state_from_peer(peer: Option<PeerAddress>) -> SlotState {
    match peer {
        Some(peer) if peer.is_valid => SlotState::Disconnected {
            addr: peer.address,
            format: if peer.legacy {
                AdvFormat::Legacy
            } else {
                AdvFormat::Current
            },
            // Re-verify once per boot so a reflashed peripheral cannot stay pinned to a
            // stale codec indefinitely; runtime disconnects preserve `format_verified`.
            format_verified: false,
        },
        _ => SlotState::NoAddr,
    }
}

fn on_session_ended(slot: SlotState, end: SessionEnd, peer_cleared: bool) -> SlotState {
    if peer_cleared {
        return SlotState::NoAddr;
    }
    match slot {
        SlotState::Connected { addr, format } | SlotState::Disconnected { addr, format, .. } => {
            SlotState::Disconnected {
                addr,
                format,
                format_verified: end == SessionEnd::Disconnected,
            }
        }
        SlotState::NoAddr => SlotState::NoAddr,
    }
}

/// Next radio operation chosen by [`scan_and_connect_peripherals`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CentralAction {
    ConnectVerified,
    VerifyFormats,
    DiscoverNew,
    WaitSessionEnd,
    WaitWakeup,
}

fn next_central_action(slots: &[SlotState], sleeping: bool, defer_verified: bool) -> CentralAction {
    let mut has_verified = false;
    let mut has_unverified = false;
    let mut has_no_addr = false;
    let mut all_connected = true;
    for slot in slots {
        match slot {
            SlotState::Disconnected {
                format_verified: true, ..
            } => {
                has_verified = true;
                all_connected = false;
            }
            SlotState::Disconnected {
                format_verified: false, ..
            } => {
                has_unverified = true;
                all_connected = false;
            }
            SlotState::NoAddr => {
                has_no_addr = true;
                all_connected = false;
            }
            SlotState::Connected { .. } => {}
        }
    }
    let can_defer = has_unverified || (!sleeping && has_no_addr);
    if has_verified && !(defer_verified && can_defer) {
        CentralAction::ConnectVerified
    } else if has_unverified {
        CentralAction::VerifyFormats
    } else if all_connected {
        CentralAction::WaitSessionEnd
    } else if sleeping || !has_no_addr {
        CentralAction::WaitWakeup
    } else {
        CentralAction::DiscoverNew
    }
}

/// Decode a GATT notification from a split peripheral and reject frames that
/// are undecodable or carry central-to-peripheral-only variants (such as stock
/// `BatteryState` variant 8 misdecoded under the current enum).
fn decode_central_notification(data: &[u8], legacy: bool) -> Result<SplitMessage, SplitDriverError> {
    let message = if legacy {
        super::legacy::decode_legacy(data)?
    } else {
        postcard::from_bytes(data).map_err(|_| SplitDriverError::DeserializeError)?
    };
    if matches!(
        message,
        SplitMessage::Key(_) | SplitMessage::Pointing(_) | SplitMessage::BatteryStatus(_)
    ) {
        Ok(message)
    } else {
        Err(SplitDriverError::DeserializeError)
    }
}

/// Reconcile a live advertisement observed during pre-connect verification against
/// `peripheral_slots`, returning any [`PeerAddress`] updates to persist in storage.
fn reconcile_verified_peripheral(
    peripheral_slots: &mut [SlotState],
    seen_addr: [u8; 6],
    advertised_id: u8,
    observed_format: AdvFormat,
) -> heapless::Vec<PeerAddress, 2> {
    let mut updates = heapless::Vec::new();
    let Some(slot_id) = peripheral_slots.iter().position(|slot| {
        matches!(
            slot,
            SlotState::Disconnected {
                addr,
                format_verified: false,
                ..
            } if *addr == seen_addr
        )
    }) else {
        return updates;
    };

    let SlotState::Disconnected {
        addr,
        format: stored_format,
        ..
    } = peripheral_slots[slot_id]
    else {
        return updates;
    };

    if advertised_id as usize != slot_id {
        warn!(
            "Peripheral {:?} advertised id {} instead of stored slot {}, clearing stale slot",
            addr, advertised_id, slot_id
        );
        peripheral_slots[slot_id] = SlotState::NoAddr;
        let _ = updates.push(PeerAddress::new(slot_id as u8, false, [0; 6]));
        if let Some(target_slot) = peripheral_slots.get_mut(advertised_id as usize)
            && matches!(target_slot, SlotState::NoAddr)
        {
            *target_slot = SlotState::Disconnected {
                addr,
                format: observed_format,
                format_verified: true,
            };
            let _ = updates.push(PeerAddress::new_with_format(advertised_id, true, addr, observed_format));
        }
        return updates;
    }

    if observed_format != stored_format {
        info!(
            "Peripheral {} ({:?}) changed adv format {} -> {}",
            slot_id,
            addr,
            format_label(stored_format),
            format_label(observed_format)
        );
        let _ = updates.push(PeerAddress::new_with_format(slot_id as u8, true, addr, observed_format));
    }
    peripheral_slots[slot_id] = SlotState::Disconnected {
        addr,
        format: observed_format,
        format_verified: true,
    };
    updates
}

// The split service and its two characteristics, declared by `#[gatt_service]`
// in `split::ble::peripheral` and discovered by UUID here.
const SPLIT_SERVICE_UUID: u128 = 0x4dd5fbaa_18e5_4b07_bf0a_353698659946;
const MESSAGE_TO_CENTRAL_UUID: u128 = 0x0e6313e3_bd0b_45c2_8d2e_37a2e8128bc3;
const MESSAGE_TO_PERIPHERAL_UUID: u128 = 0x4b3514fb_cae4_4d38_a097_3a2a3d1c3b9c;
#[cfg(feature = "custom_message")]
const CUSTOM_TO_CENTRAL_UUID: u128 = 0x5f2a7c14_9b3e_4a51_8d76_2c1e4b8a6f03;
#[cfg(feature = "custom_message")]
const CUSTOM_TO_PERIPHERAL_UUID: u128 = 0x5f2a7c15_9b3e_4a51_8d76_2c1e4b8a6f03;

/// Scan for peripheral addresses, connect them, and hand each connection to
/// that slot's session; sessions report back on `ended`.
pub(crate) async fn scan_and_connect_peripherals<'a, C: Controller + CentralCmds>(
    stack: &'a Stack<'_, C, DefaultPacketPool>,
    conns: &[Channel<NoopRawMutex, PeripheralLink<'a>, 1>; crate::NUM_SPLIT_PERIPHERALS],
    ended: &Channel<NoopRawMutex, (usize, SessionEnd), { crate::NUM_SPLIT_PERIPHERALS }>,
) {
    // Keep one ClearPeer subscriber armed across every scan/connect/sleep phase whenever
    // a slot is available, so ClearPeerEvent is never dropped on an unsubscribed channel.
    let mut clear_peer_sub = if crate::CLEAR_PEER_EVENT_SUB_SIZE > 0 {
        Some(ClearPeerEvent::subscriber())
    } else {
        None
    };

    // Load each peripheral's stored address and previously verified format first.
    let mut peripheral_slots: [SlotState; crate::NUM_SPLIT_PERIPHERALS] = core::array::from_fn(|_| SlotState::NoAddr);
    for (id, slot) in peripheral_slots.iter_mut().enumerate() {
        let stored = match read(StorageKey::PeerAddress(id as u8)).await {
            Ok(Some(StorageValue::PeerAddress(peer))) => Some(peer),
            _ => None,
        };
        *slot = slot_state_from_peer(stored);
    }

    let mut central = stack.central();
    let mut defer_verified = false;
    wait_for_stack_started().await;
    loop {
        // Keep the verified peer format across normal runtime disconnects so central
        // connects directly to the peripheral's 10s directed advertisement; re-verify
        // passively only after GATT/codec/auth failure or explicit ClearPeer.
        while let Ok((id, end)) = ended.try_receive() {
            let was_connected = matches!(peripheral_slots[id], SlotState::Connected { .. });
            let cleared = take_peer_cleared(id);
            peripheral_slots[id] = on_session_ended(peripheral_slots[id], end, cleared);
            if cleared {
                defer_verified = false;
                let item = StorageItem::PeerAddress(PeerAddress::new(id as u8, false, [0; 6]));
                store_unchecked(item).await;
            } else if was_connected && end == SessionEnd::Disconnected {
                defer_verified = false;
            }
        }
        let connected_count = peripheral_slots
            .iter()
            .filter(|s| matches!(s, SlotState::Connected { .. }))
            .count();
        if clear_peer_sub.is_none() && connected_count < crate::CLEAR_PEER_EVENT_SUB_SIZE {
            clear_peer_sub = Some(ClearPeerEvent::subscriber());
        }
        if poll_pending_clear_peer(&mut clear_peer_sub) {
            mark_peers_cleared();
        }
        let cleared_ids = PEER_CLEARED.lock(|cleared| {
            let mut flags = cleared.get();
            let slots = &mut peripheral_slots;
            let ids = reconcile_clear_peer(slots, &mut flags, &mut defer_verified);
            cleared.set(flags);
            ids
        });
        for id in cleared_ids {
            let item = StorageItem::PeerAddress(PeerAddress::new(id, false, [0; 6]));
            store_unchecked(item).await;
        }

        // Put every verified pending address in one accept list: the controller connects
        // to whichever peripheral answers first, so an absent one doesn't block
        // a present one for the whole timeout window.
        let mut verified_pending: heapless::Vec<(usize, [u8; 6], AdvFormat), { crate::NUM_SPLIT_PERIPHERALS }> =
            heapless::Vec::new();
        let mut unverified_pending: heapless::Vec<(usize, [u8; 6], AdvFormat), { crate::NUM_SPLIT_PERIPHERALS }> =
            heapless::Vec::new();
        for (id, slot) in peripheral_slots.iter().enumerate() {
            if let SlotState::Disconnected {
                addr,
                format,
                format_verified,
            } = slot
            {
                if *format_verified {
                    let _ = verified_pending.push((id, *addr, *format));
                } else {
                    let _ = unverified_pending.push((id, *addr, *format));
                }
            }
        }
        let action = next_central_action(&peripheral_slots, crate::state::current_sleep_state(), defer_verified);
        if action == CentralAction::ConnectVerified {
            // Connect to `Disconnected` peripherals whose advertised format is verified.
            let targets: heapless::Vec<Address, { crate::NUM_SPLIT_PERIPHERALS }> = verified_pending
                .iter()
                .map(|(_, addr, _)| Address::random(*addr))
                .collect();
            let config = ConnectConfig {
                connect_params: default_split_conn_params(),
                scan_config: ScanConfig {
                    filter_accept_list: &targets,
                    ..scan_config(SPLIT_CENTRAL_SCAN_WINDOW)
                },
            };
            info!("Start connecting, {} peripheral(s) pending", verified_pending.len());
            let connected = match select(
                with_timeout(Duration::from_secs(15), connect(&mut central, &config)),
                wait_clear_peer(&mut clear_peer_sub),
            )
            .await
            {
                Either::First(Ok(Ok(conn))) => {
                    let peer = conn.peer_address();
                    if let Some(&(id, addr, format)) = verified_pending
                        .iter()
                        .find(|(_, addr, _)| Address::random(*addr) == peer)
                    {
                        info!("Connected to peripheral {}", id);
                        peripheral_slots[id] = SlotState::Connected { addr, format };
                        let active_managers = peripheral_slots
                            .iter()
                            .filter(|s| matches!(s, SlotState::Connected { .. }))
                            .count();
                        if active_managers >= crate::CLEAR_PEER_EVENT_SUB_SIZE {
                            if poll_pending_clear_peer(&mut clear_peer_sub) {
                                mark_peers_cleared();
                            }
                            clear_peer_sub = None;
                        }
                        conns[id].send((conn, format)).await;
                    } else {
                        warn!("Connected peer {:?} matches no pending slot", peer.addr);
                    }
                    true
                }
                Either::First(Ok(Err(e))) => {
                    error!("Connect error: {:?}", e);
                    Timer::after_millis(500).await;
                    false
                }
                Either::First(Err(_)) => {
                    debug!(
                        "Connect timeout, keeping {} verified peripheral address(es)",
                        verified_pending.len()
                    );
                    false
                }
                Either::Second(()) => {
                    info!("ClearPeer requested while disconnected, clearing peripheral addresses");
                    mark_peers_cleared();
                    true
                }
            };
            // If connecting to the peripheral failed, allow unverified/NoAddr slots a
            // scan turn next, and pause while the central is sleeping.
            if connected {
                defer_verified = false;
            } else {
                defer_verified = true;
                wait_until_wakeup(ended, &mut clear_peer_sub).await;
            }
        } else if action == CentralAction::VerifyFormats {
            defer_verified = false;
            // Confirm the current advertised wire format of known peripheral address(es)
            // before opening a session, so reflashing between stock and current firmware
            // on the same FICR address refreshes the codec instead of reusing a stale tag.
            let targets: heapless::Vec<Address, { crate::NUM_SPLIT_PERIPHERALS }> = unverified_pending
                .iter()
                .map(|(_, addr, _)| Address::random(*addr))
                .collect();
            let _watch_guard = set_watched_pending(&targets);
            PENDING_ADV_SEEN.reset();
            info!(
                "Verifying adv format for {} known peripheral(s)",
                unverified_pending.len()
            );
            let session = start_scan(stack, SPLIT_CENTRAL_SCAN_WINDOW, &targets).await;
            // Allow time for any initial 10s directed-advertising phase to fall back to
            // undirected advertising carrying decodable format data.
            let event = with_timeout(
                Duration::from_secs(30),
                select3(
                    PENDING_ADV_SEEN.wait(),
                    ended.ready_to_receive(),
                    wait_clear_peer(&mut clear_peer_sub),
                ),
            )
            .await;
            session.stop().await;
            drop(_watch_guard);

            match event {
                Ok(Either3::First((seen_addr, advertised_id, observed_format))) => {
                    for update in
                        reconcile_verified_peripheral(&mut peripheral_slots, seen_addr, advertised_id, observed_format)
                    {
                        store_unchecked(StorageItem::PeerAddress(update)).await;
                    }
                }
                Ok(Either3::Second(())) => {}
                Ok(Either3::Third(())) => {
                    info!("ClearPeer requested during format verification, clearing peripheral addresses");
                    mark_peers_cleared();
                }
                Err(_) => {
                    if crate::state::current_sleep_state() {
                        warn!(
                            "Format verification timeout while asleep, keeping {} address(es)",
                            unverified_pending.len()
                        );
                    } else {
                        warn!(
                            "Format verification timeout, clearing {} address(es)",
                            unverified_pending.len()
                        );
                        for &(id, _, _) in &unverified_pending {
                            peripheral_slots[id] = SlotState::NoAddr;
                        }
                    }
                    wait_until_wakeup(ended, &mut clear_peer_sub).await;
                }
            }
        } else if action == CentralAction::WaitSessionEnd {
            // All peripherals are connected: wait until a session ends or ClearPeer fires.
            let clear_wait = wait_clear_peer(&mut clear_peer_sub);
            let event = select(ended.ready_to_receive(), clear_wait).await;
            if matches!(event, Either::Second(())) {
                mark_peers_cleared();
            }
        } else if action == CentralAction::WaitWakeup {
            // There's empty peripheral slot, and the central is sleeping,
            // don't scanning, just wait.
            wait_until_wakeup(ended, &mut clear_peer_sub).await;
        } else {
            defer_verified = false;
            // Place the `NoAddr` peripherals by scanning for them.
            info!("Start scanning peripherals");
            PERIPHERAL_FOUND.reset();
            let session = start_scan(stack, SPLIT_CENTRAL_SCAN_WINDOW, &[]).await;
            let event = with_timeout(
                Duration::from_secs(30),
                select3(
                    PERIPHERAL_FOUND.wait(),
                    ended.ready_to_receive(),
                    wait_clear_peer(&mut clear_peer_sub),
                ),
            )
            .await;
            // Wait until the controller has confirmed the stop: it refuses an
            // initiator until then.
            session.stop().await;
            info!("Stop scanning");
            if let Ok(Either3::First((id, addr, format))) = event {
                // The id comes off the air — bounds-check it. Keep the first
                // address seen for a slot; an occupied slot is cleared only
                // when connecting to it times out.
                match peripheral_slots.get_mut(id as usize) {
                    Some(slot) if matches!(slot, SlotState::NoAddr) => {
                        let addr = addr.into_inner();
                        info!("Scanned new peripheral {:?}, format {}", addr, format_label(format));
                        *slot = SlotState::Disconnected {
                            addr,
                            format,
                            format_verified: true,
                        };
                        store_unchecked(StorageItem::PeerAddress(PeerAddress::new_with_format(
                            id, true, addr, format,
                        )))
                        .await;
                    }
                    _ => {}
                }
            } else if let Ok(Either3::Third(())) = event {
                info!("ClearPeer requested during discovery, clearing peripheral addresses");
                mark_peers_cleared();
            }
        }
    }
}

async fn wait_until_wakeup(
    ended: &Channel<NoopRawMutex, (usize, SessionEnd), { crate::NUM_SPLIT_PERIPHERALS }>,
    clear_peer_sub: &mut Option<ClearPeerSub>,
) {
    while crate::state::current_sleep_state() {
        let wake = select(ended.ready_to_receive(), wait_clear_peer(clear_peer_sub));
        match with_timeout(Duration::from_secs(1), wake).await {
            Ok(Either::First(())) => return,
            Ok(Either::Second(())) => {
                mark_peers_cleared();
                return;
            }
            Err(_) => {}
        }
    }
}

// When no peripheral address is saved, the central should first scan for peripheral.
// This handler is used to handle the scan result.
pub(crate) struct ScanHandler;

impl ScanHandler {
    fn on_reports<'a>(&self, reports: impl Iterator<Item = (BdAddr, &'a [u8])>) {
        self.on_adv_packets(reports.map(|(addr, data)| (Address::random(addr.into_inner()), data, false)));
    }

    fn on_adv_packets<'a>(&self, reports: impl Iterator<Item = (Address, &'a [u8], bool)>) {
        let watching_pending = has_watched_pending();
        for (address, data, directed) in reports {
            // Directed advertisements carry no AD data and are sent by both stock and
            // current peripherals; only undirected split advertisements can verify format.
            if directed {
                continue;
            }
            let Some((Adv::SplitPeripheral { id }, format)) = Adv::decode_report(data) else {
                continue;
            };
            if watching_pending {
                if is_watched_pending(address) {
                    info!(
                        "Verified split peripheral: id={:?}, addr={:?}, format {}",
                        id,
                        address.addr,
                        format_label(format)
                    );
                    PENDING_ADV_SEEN.signal((address.addr.into_inner(), id, format));
                    break;
                }
                continue;
            }
            info!(
                "Found split peripheral: id={:?}, addr={:?}, format {}",
                id,
                address.addr,
                format_label(format)
            );
            PERIPHERAL_FOUND.signal((id, address.addr, format));
            break;
        }
    }
}

impl EventHandler for ScanHandler {
    #[cfg(feature = "ext_adv")]
    fn on_ext_adv_reports(&self, it: bt_hci::param::LeExtAdvReportsIter<'_>) {
        self.on_adv_packets(it.map_while(Result::ok).map(|report| {
            (
                Address::new(report.addr_kind, report.addr),
                report.data,
                report.event_kind.directed(),
            )
        }));
    }

    fn on_adv_reports(&self, it: LeAdvReportsIter<'_>) {
        self.on_adv_packets(it.map_while(Result::ok).map(|report| {
            (
                Address::new(report.addr_kind, report.addr),
                report.data,
                report.event_kind == LeAdvEventKind::AdvDirectInd,
            )
        }));
    }
}

/// Serve every peripheral slot: take each link established by
/// [`scan_and_connect_peripherals`], run the split session over it until it ends, and
/// report back so the radio reconnects or rediscovers the peripheral.
pub(crate) async fn run_peripheral_sessions<
    'a,
    #[cfg(not(feature = "subrating"))] C: Controller
        + ControllerCmdAsync<LeSetPhy>
        + ControllerCmdSync<LeReadPhy>
        + ControllerCmdSync<LeReadLocalSupportedFeatures>,
    #[cfg(feature = "subrating")] C: Controller
        + ControllerCmdAsync<LeSetPhy>
        + ControllerCmdSync<LeReadPhy>
        + ControllerCmdSync<LeReadLocalSupportedFeatures>
        + ControllerCmdAsync<LeSubrateRequest>,
>(
    conns: &[Channel<NoopRawMutex, PeripheralLink<'a>, 1>; crate::NUM_SPLIT_PERIPHERALS],
    ended: &Channel<NoopRawMutex, (usize, SessionEnd), { crate::NUM_SPLIT_PERIPHERALS }>,
    stack: &'a Stack<'_, C, DefaultPacketPool>,
    matrix_configs: &[PeripheralMatrixConfig; crate::NUM_SPLIT_PERIPHERALS],
) -> ! {
    trace!("SPLIT_MESSAGE_MAX_SIZE: {}", SPLIT_MESSAGE_MAX_SIZE);
    let mut sessions = crate::ble::array_from_fn::<_, { crate::NUM_SPLIT_PERIPHERALS }>(|id| {
        async move {
            loop {
                let (conn, format) = conns[id].receive().await;
                set_peripheral_connected(id, true);
                let end = run_central_manager_task(id, stack, &conn, format, matrix_configs[id]).await;
                set_peripheral_connected(id, false);
                release_peripheral_keys(id, matrix_configs[id]).await;
                // Dropping the last handle files a disconnect request that the stack
                // runner serves on its own; the pause lets that finish and lets the
                // peripheral advertise again, so the reconnect finds a clean state.
                drop(conn);
                Timer::after_millis(500).await;
                ended.send((id, end)).await;
            }
        }
    });
    // Pinned in place, like the host workers in `run_ble_keyboard`.
    // SAFETY: shadowed, so the array is never moved again.
    let sessions = unsafe { Pin::new_unchecked(&mut sessions) };
    select_slice(sessions).await;
    unreachable!("peripheral sessions run forever")
}

/// Default connection parameters for the central <-> peripheral connection.
fn default_split_conn_params() -> RequestedConnParams {
    RequestedConnParams {
        min_connection_interval: Duration::from_micros(7500),
        max_connection_interval: Duration::from_micros(7500),
        max_latency: 30, // 232.5ms, same as the awake subrate params
        supervision_timeout: Duration::from_secs(6),
        ..Default::default()
    }
}

/// Connection parameters for the central <-> peripheral connection while the central sleeps.
fn sleep_split_conn_params() -> RequestedConnParams {
    if crate::state::active_transport().is_some() {
        RequestedConnParams {
            min_connection_interval: Duration::from_millis(20),
            max_connection_interval: Duration::from_millis(20),
            max_latency: 200, // 4s
            supervision_timeout: Duration::from_secs(15),
            ..Default::default()
        }
    } else {
        RequestedConnParams {
            min_connection_interval: Duration::from_millis(200),
            max_connection_interval: Duration::from_millis(200),
            max_latency: 20, // ~4s
            supervision_timeout: Duration::from_secs(15),
            ..Default::default()
        }
    }
}

#[cfg(feature = "subrating")]
pub(crate) mod subrating {
    // Measurements on nrf52840 for subrate request parameters:
    //    |-------+------+-----+------+---------+------------|---------|
    //    |   HCL | [ms] |  SF | [ms] | IC [µA] |  KPL [ms]  | IP [µA] |
    //    |-------+------+-----+------+---------+------------|---------|
    //    |    60 |  450 |  10 |   75 |      80 |  41 /   82 |      21 |
    //    |    30 |  225 |  30 |  225 |      75 | 116 /  232 |      21 |
    // ==>|    60 |  450 |  30 |  225 |      59 | 116 /  232 |      21 |<== Connected Sleep
    //    |   180 | 1350 |  30 |  225 |      48 | 116 /  232 |      21 |
    //    |   300 | 2250 |  30 |  225 |      48 | 116 /  232 |      21 |
    //    |    30 |  225 |  60 |  450 |      63 | 228 /  457 |      21 |
    //    |    60 |  450 |  60 |  450 |      48 | 228 /  457 |      21 |
    //    |   180 | 1350 |  60 |  450 |      39 | 228 /  457 |      21 |
    //    |   300 | 2250 |  60 |  450 |      34 | 228 /  457 |      21 |
    //    |   300 | 2250 | 120 |  900 |      32 | 453 /  907 |      21 |
    // ==>| no HC |      | 100 |  750 |      24 | 378 /  757 |      21 |<== Disconnected Sleep
    //    | no HC |      | 125 |  937 |      22 | 472 /  945 |      21 |
    //    | no HC |      | 250 | 1875 |      21 | 941 / 1882 |      24 |
    //    |-------+------+-----+------+---------+------------|---------|
    //    HCL .. Host Connection max latency (host <-> central, assumes 7.5ms interval)
    //    SF ... Subrate Factor split connection
    //    IC ... Central average current
    //    KPL .. Key Press latency (mean/worst)
    //    IP ... Peripheral average current
    //
    //
    // In active mode without pressing any key, the peripheral current depends on the max
    // latency of the split connection:
    //    | max_latency |  [ms] | min_timeout [ms] | IP [µA] |
    //    |-------------+-------+------------------+---------|
    //    |          10 |    75 |              165 |      72 |
    // ==>|          30 |   225 |              465 |      38 |<== Default Params
    //    |          60 |   450 |              915 |      30 |
    //    |         300 |  2250 |             4515 |      21 |
    //    |-------------+-------+------------------+---------|

    use bt_hci::cmd::le::{LeSubrateRequest, LeSubrateRequestParams};
    use bt_hci::controller::ControllerCmdAsync;
    use bt_hci::param::{ConnHandle, Duration, Error as HciError};
    use trouble_host::prelude::*;

    const SLEEP_HOST_CONN_SUBRATE: u16 = 30;
    const SLEEP_NO_HOST_SUBRATE: u16 = 100;

    // In some cases, the subrate request procedure does not complete with only one continuation.
    const SLEEP_CONTINUATION_NUMBER: u16 = 2;

    const fn calc_max_latency(subrate_max: u16) -> u16 {
        // BLE spec requires: Subrate_Max * (Max_Latency + 1) <= 500.
        // We use 250 here to tolerant clock drift(max 500 ppm).
        (250 / subrate_max) - 1
    }

    /// Default subrating params when the central is awake.
    pub(super) fn default_split_subrating_params(handle: ConnHandle) -> LeSubrateRequestParams {
        LeSubrateRequestParams {
            handle,
            subrate_min: 1,
            subrate_max: 1,
            max_latency: 30,
            continuation_number: 0,
            supervision_timeout: Duration::from_secs(6),
        }
    }

    pub(super) fn sleep_split_subrating_params(handle: ConnHandle) -> LeSubrateRequestParams {
        let subrate = if crate::state::active_transport().is_some() {
            SLEEP_HOST_CONN_SUBRATE
        } else {
            SLEEP_NO_HOST_SUBRATE
        };

        LeSubrateRequestParams {
            handle,
            subrate_min: subrate,
            subrate_max: subrate,
            max_latency: calc_max_latency(subrate), // answers every 3600ms with a host, 3750ms without
            continuation_number: SLEEP_CONTINUATION_NUMBER,
            supervision_timeout: Duration::from_millis(15_000),
        }
    }

    pub(crate) async fn update_subrate_factor<C: Controller + ControllerCmdAsync<LeSubrateRequest>, P: PacketPool>(
        stack: &Stack<'_, C, P>,
        params: LeSubrateRequestParams,
    ) -> bool {
        for _ in 0..10 {
            let subrate_request = LeSubrateRequest::from(params);
            match stack.async_command(subrate_request).await {
                Ok(_) => {
                    debug!("[update_subrate_factor] requested {:?}", params);
                    return true;
                }
                Err(BleHostError::BleHost(Error::Hci(error))) => {
                    // A connection runs one link-layer control procedure at a time, and
                    // a fresh one is still running its own.
                    if error == HciError::CONTROLLER_BUSY || error == HciError::DIFFERENT_TRANSACTION_COLLISION {
                        info!("[update_subrate_factor] controller busy, retrying: {:?}", error);
                        embassy_time::Timer::after_millis(100).await;
                        continue;
                    }
                    if error == HciError::UNKNOWN_CONN_IDENTIFIER {
                        error!("[update_subrate_factor] stale split link, rebooting");
                        embassy_time::Timer::after_millis(100).await;
                        crate::boot::reboot_keyboard();
                    }
                    error!("[update_subrate_factor] HCI error: {:?}", error);
                    return false;
                }
                Err(e) => {
                    error!("[update_subrate_factor] BLE host error: {:?}", e);
                    return false;
                }
            }
        }
        warn!("[update_subrate_factor] controller stayed busy, giving up");
        false
    }
}

async fn run_central_manager_task<
    'b,
    's: 'b,
    #[cfg(not(feature = "subrating"))] C: Controller
        + ControllerCmdAsync<LeSetPhy>
        + ControllerCmdSync<LeReadPhy>
        + ControllerCmdSync<LeReadLocalSupportedFeatures>,
    #[cfg(feature = "subrating")] C: Controller
        + ControllerCmdAsync<LeSetPhy>
        + ControllerCmdSync<LeReadPhy>
        + ControllerCmdSync<LeReadLocalSupportedFeatures>
        + ControllerCmdAsync<LeSubrateRequest>,
    P: PacketPool,
>(
    id: usize,
    stack: &'b Stack<'s, C, P>,
    conn: &Connection<'b, P>,
    format: AdvFormat,
    matrix_config: PeripheralMatrixConfig,
) -> SessionEnd {
    let client = match GattClient::<C, P, 10>::new(stack, conn).await {
        Ok(client) => client,
        Err(e) => {
            error!("BLE central GATT client init error: {:?}", e);
            return SessionEnd::ReverifyFormat;
        }
    };

    // Split link uses 2M PHY always.
    update_ble_phy(stack, conn, PhyKind::Le2M).await;

    info!("Updating connection parameters for peripheral");
    update_conn_params(stack, conn, &default_split_conn_params()).await;

    let session_end = Cell::new(SessionEnd::ReverifyFormat);
    match select3(
        ble_central_task(&client, conn),
        discover_and_run_manager(id, &client, format, matrix_config, &session_end),
        update_conn_params_on_sleep_change(stack, conn),
    )
    .await
    {
        Either3::First((result, end)) => {
            if let Err(e) = result {
                error!("BLE central error: {:?}", e);
            }
            end
        }
        Either3::Second(result) => {
            if let Err(e) = result {
                error!("BLE central manager error: {:?}", e);
            }
            session_end.get()
        }
        Either3::Third(result) => {
            if let Err(e) = result {
                error!("BLE central conn param task error: {:?}", e);
            }
            SessionEnd::Disconnected
        }
    }
}

async fn ble_central_task<'a, C: Controller + ControllerCmdAsync<LeSetPhy>, P: PacketPool>(
    client: &GattClient<'a, C, P, 10>,
    conn: &Connection<'a, P>,
) -> (Result<(), BleHostError<C::Error>>, SessionEnd) {
    // Watch for the disconnect; draining the other events keeps the small
    // per-connection queue from sitting full and dropping it.
    let conn_events = async {
        loop {
            match conn.next().await {
                ConnectionEvent::Disconnected { reason } => {
                    info!("Connection lost: {:?}", reason);
                    return if reason == Status::AUTHENTICATION_FAILURE {
                        SessionEnd::ReverifyFormat
                    } else {
                        SessionEnd::Disconnected
                    };
                }
                ConnectionEvent::PairingFailed(err) => {
                    warn!("Split link pairing failed: {:?}", err);
                    return SessionEnd::ReverifyFormat;
                }
                _ => {}
            }
        }
    };

    match select(client.task(), conn_events).await {
        Either::First(e) => (e, SessionEnd::Disconnected),
        Either::Second(end) => (Ok(()), end),
    }
}

/// Discover the split service on the connected peripheral, then run its
/// [`PeripheralManager`] over the GATT link.
async fn discover_and_run_manager<'c, C: Controller + ControllerCmdAsync<LeSetPhy>, P: PacketPool>(
    id: usize,
    client: &'c GattClient<'_, C, P, 10>,
    format: AdvFormat,
    matrix_config: PeripheralMatrixConfig,
    session_end: &'c Cell<SessionEnd>,
) -> Result<(), BleHostError<C::Error>> {
    let services = client
        .services_by_uuid(&Uuid::new_long(SPLIT_SERVICE_UUID.to_le_bytes()))
        .await?;
    info!("Services found");
    let Some(service) = services.first() else {
        warn!("Split service not found on peripheral {}", id);
        return Ok(());
    };
    let message_to_central = client
        .characteristic_by_uuid::<GattSplitMessage>(service, &Uuid::new_long(MESSAGE_TO_CENTRAL_UUID.to_le_bytes()))
        .await?;
    info!("Message to central found");
    let message_to_peripheral = client
        .characteristic_by_uuid::<GattSplitMessage>(service, &Uuid::new_long(MESSAGE_TO_PERIPHERAL_UUID.to_le_bytes()))
        .await?;
    info!("Subscribing notifications");
    let listener = client.subscribe(&message_to_central, false).await?;
    let split_ble_driver = BleSplitCentralDriver {
        listener,
        message_to_peripheral,
        client,
        session_end,
        legacy: format == AdvFormat::Legacy,
    };
    if PEER_CLEARED.lock(|cleared| cleared.get()[id]) {
        let mut driver = split_ble_driver;
        let _ = driver.write(&SplitMessage::ClearPeer).await;
        session_end.set(SessionEnd::Disconnected);
        return Ok(());
    }
    #[cfg(not(feature = "custom_message"))]
    {
        session_end.set(SessionEnd::Disconnected);
        PeripheralManager::new(split_ble_driver, id, matrix_config).run().await;
    }
    // A peripheral built without `custom_message` has no such characteristics;
    #[cfg(feature = "custom_message")]
    {
        use postcard::experimental::max_size::MaxSize;

        use crate::custom_message::{CustomMessage, CustomMessageTarget, forward, send};
        use crate::event::publish_event;

        let to_central = client
            .characteristic_by_uuid::<heapless::Vec<u8, { CustomMessage::POSTCARD_MAX_SIZE }>>(
                service,
                &Uuid::new_long(CUSTOM_TO_CENTRAL_UUID.to_le_bytes()),
            )
            .await
            .ok();
        let to_peripheral = client
            .characteristic_by_uuid::<heapless::Vec<u8, { CustomMessage::POSTCARD_MAX_SIZE }>>(
                service,
                &Uuid::new_long(CUSTOM_TO_PERIPHERAL_UUID.to_le_bytes()),
            )
            .await
            .ok();
        let mut incoming = match &to_central {
            Some(characteristic) => Some(client.subscribe(characteristic, false).await?),
            None => None,
        };
        session_end.set(SessionEnd::Disconnected);

        let from_peripheral = async {
            match incoming.as_mut() {
                None => core::future::pending().await,
                Some(listener) => loop {
                    let notification = listener.next().await;
                    match postcard::from_bytes::<CustomMessage>(notification.as_ref()) {
                        // A central is the one board with links on both sides: it relays
                        // what is headed past it and delivers what names it.
                        Ok(message) => match message.target {
                            CustomMessageTarget::Dongle => send(message),
                            CustomMessageTarget::Central => publish_event(message),
                            CustomMessageTarget::Peripherals => (),
                        },
                        Err(_) => warn!("[split] undecodable custom message dropped"),
                    }
                },
            }
        };

        let to_this_peripheral = async {
            let Some(characteristic) = to_peripheral.as_ref() else {
                return core::future::pending().await;
            };
            forward(Some(CustomMessageTarget::Peripherals), async |encoded| {
                client
                    .write_characteristic_without_response(characteristic, encoded)
                    .await
            })
            .await
        };

        select3(
            PeripheralManager::new(split_ble_driver, id, matrix_config).run(),
            from_peripheral,
            to_this_peripheral,
        )
        .await;
    }
    info!("Peripheral manager stopped");
    Ok(())
}

/// [`SplitReader`]/[`SplitWriter`] over the peripheral's GATT link: reads are
/// notifications on `message_to_central`, writes go to `message_to_peripheral`.
struct BleSplitCentralDriver<'a, 'b, 'c, C: Controller + ControllerCmdAsync<LeSetPhy>, P: PacketPool> {
    listener: NotificationListener<'b, { trouble_host::config::GATT_CLIENT_NOTIFICATION_MTU }>,
    message_to_peripheral: Characteristic<GattSplitMessage>,
    client: &'c GattClient<'a, C, P, 10>,
    session_end: &'c Cell<SessionEnd>,
    legacy: bool,
}

impl<'a, 'b, 'c, C: Controller + ControllerCmdAsync<LeSetPhy>, P: PacketPool> SplitReader
    for BleSplitCentralDriver<'a, 'b, 'c, C, P>
{
    async fn read(&mut self) -> Result<SplitMessage, SplitDriverError> {
        let data = self.listener.next().await;
        let Ok(message) = decode_central_notification(data.as_ref(), self.legacy) else {
            warn!("Split notification rejected by codec, requesting re-verification");
            self.session_end.set(SessionEnd::ReverifyFormat);
            return Err(SplitDriverError::Disconnected);
        };
        debug!("Received split message: {:?}", message);

        // Key events from the peripheral count as activity for sleep management
        if matches!(message, SplitMessage::Key(_) | SplitMessage::Pointing(_)) {
            report_activity();
        }

        Ok(message)
    }
}

impl<'a, 'b, 'c, C: Controller + ControllerCmdAsync<LeSetPhy>, P: PacketPool> SplitWriter
    for BleSplitCentralDriver<'a, 'b, 'c, C, P>
{
    async fn write(&mut self, message: &SplitMessage) -> Result<usize, SplitDriverError> {
        if self.legacy {
            let mut buf = [0u8; SPLIT_MESSAGE_MAX_SIZE];
            let Some(len) = super::legacy::encode_legacy(message, &mut buf)? else {
                return Ok(0);
            };
            if let Err(e) = self
                .client
                .write_characteristic_without_response(&self.message_to_peripheral, &buf[..len])
                .await
            {
                if let BleHostError::BleHost(Error::NotFound) = e {
                    error!("Peripheral disconnected");
                    return Err(SplitDriverError::Disconnected);
                }
                error!("BLE message_to_peripheral_write error: {:?}", e);
            }
            return Ok(len);
        }
        let gatt_msg = GattSplitMessage::try_from(message)?;
        if let Err(e) = self
            .client
            .write_characteristic_without_response(&self.message_to_peripheral, gatt_msg.as_gatt())
            .await
        {
            if let BleHostError::BleHost(Error::NotFound) = e {
                error!("Peripheral disconnected");
                return Err(SplitDriverError::Disconnected);
            }
            error!("BLE message_to_peripheral_write error: {:?}", e);
        }

        Ok(gatt_msg.len)
    }
}

/// Keep one peripheral link's connection parameters in sync with the keyboard's
/// sleep state. Runs for as long as the link is up.
async fn update_conn_params_on_sleep_change<
    'b,
    's: 'b,
    #[cfg(not(feature = "subrating"))] C: Controller + ControllerCmdAsync<LeSetPhy> + ControllerCmdSync<LeReadLocalSupportedFeatures>,
    #[cfg(feature = "subrating")] C: Controller + ControllerCmdAsync<LeSetPhy> + ControllerCmdAsync<LeSubrateRequest>,
    P: PacketPool,
>(
    stack: &'b Stack<'s, C, P>,
    conn: &Connection<'b, P>,
) -> Result<(), BleHostError<C::Error>> {
    let mut sleep_events = SleepStateEvent::subscriber();

    let mut sleeping = crate::state::current_sleep_state();
    if !sleeping {
        // Restart the idle timeout so service discovery isn't cut short. Asleep
        // this isn't user activity, so discovery runs on the sleep parameters.
        report_activity();
    }

    let mut sleeping_conn_param_applied = false;

    loop {
        if sleeping != sleeping_conn_param_applied {
            #[cfg(not(feature = "subrating"))]
            let sent = {
                let params = if sleeping {
                    sleep_split_conn_params()
                } else {
                    default_split_conn_params()
                };
                update_conn_params(stack, conn, &params).await
            };

            #[cfg(feature = "subrating")]
            let sent = {
                let params = if sleeping {
                    subrating::sleep_split_subrating_params(conn.handle())
                } else {
                    subrating::default_split_subrating_params(conn.handle())
                };
                subrating::update_subrate_factor(stack, params).await
            };

            if sent {
                sleeping_conn_param_applied = sleeping;
            }
        }

        sleeping = sleep_events.next_event().await.0;
    }
}

#[cfg(test)]
static SCAN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, feature = "ext_adv"))]
mod tests {
    use bt_hci::FromHciBytes;
    use bt_hci::param::{BdAddr, LeExtAdvReports};
    use trouble_host::prelude::EventHandler;

    use super::{AdvFormat, PERIPHERAL_FOUND, SCAN_TEST_LOCK, ScanHandler};

    #[test]
    fn extended_reports_discover_only_split_peripherals() {
        let _lock = SCAN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (data, expected_id) in [
            (&[0x02, 0x01, 0x04, 0x05, 0xFF, 0x53, 0x52, 0x00, 0x02][..], Some(2)),
            (&[0x04, 0xFF, 0x53, 0x52, 0x01][..], None),
            (&[0x05, 0xFF, 0x4C, 0x00, 0x00, 0x02][..], None),
        ] {
            // One legacy ADV_IND carried in an LE Extended Advertising Report.
            let mut bytes = std::vec![
                1, 0x13, 0, 1, 1, 2, 3, 4, 5, 0xC6, 1, 0, 0xFF, 0x7F, 0xC0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ];
            bytes.push(data.len() as u8);
            bytes.extend_from_slice(data);
            let (reports, rest) = LeExtAdvReports::from_hci_bytes(&bytes).unwrap();
            assert!(rest.is_empty());
            PERIPHERAL_FOUND.reset();
            ScanHandler.on_ext_adv_reports(reports.iter());
            assert_eq!(
                PERIPHERAL_FOUND.try_take(),
                expected_id.map(|id| (id, BdAddr::new([1, 2, 3, 4, 5, 0xC6]), AdvFormat::Current))
            );
        }
    }
}

#[cfg(test)]
mod scan_tests {
    use bt_hci::param::BdAddr;
    use trouble_host::prelude::Address;

    use super::{
        AdvFormat, CentralAction, PENDING_ADV_SEEN, PERIPHERAL_FOUND, PeerAddress, SCAN_TEST_LOCK, ScanHandler,
        SessionEnd, SlotState, SplitDriverError, SplitMessage, decode_central_notification, mark_peers_cleared,
        next_central_action, on_session_ended, poll_pending_clear_peer, reconcile_clear_peer,
        reconcile_verified_peripheral, set_watched_pending, slot_state_from_peer, take_peer_cleared, wait_clear_peer,
    };

    #[test]
    fn legacy_and_current_split_advertisements_signal_their_format() {
        let _lock = SCAN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let addr = BdAddr::new([1, 2, 3, 4, 5, 0xC6]);
        // The stock peripheral's advertisement: flags, the stock split
        // service UUID, and company 0xe118 carrying the peripheral id.
        let legacy = [
            0x02, 0x01, 0x06, 0x11, 0x07, 70, 153, 101, 152, 54, 53, 10, 191, 7, 75, 229, 24, 170, 251, 213, 77, 0x04,
            0xFF, 0x18, 0xE1, 0x02,
        ];
        let current = [0x02, 0x01, 0x04, 0x05, 0xFF, 0x53, 0x52, 0x00, 0x02];
        for (data, expected) in [
            (&legacy[..], (2, addr, AdvFormat::Legacy)),
            (&current[..], (2, addr, AdvFormat::Current)),
        ] {
            PERIPHERAL_FOUND.reset();
            ScanHandler.on_reports(core::iter::once((addr, data)));
            assert_eq!(PERIPHERAL_FOUND.try_take(), Some(expected));
        }
    }

    #[test]
    fn pending_verification_refreshes_stale_format_on_same_address() {
        let _lock = SCAN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let raw_addr = [1, 2, 3, 4, 5, 0xC6];
        let other_addr = [9, 8, 7, 6, 5, 0xC4];
        let current = [0x02, 0x01, 0x04, 0x05, 0xFF, 0x53, 0x52, 0x00, 0x00];
        let legacy = [
            0x02, 0x01, 0x06, 0x11, 0x07, 70, 153, 101, 152, 54, 53, 10, 191, 7, 75, 229, 24, 170, 251, 213, 77, 0x04,
            0xFF, 0x18, 0xE1, 0x00,
        ];

        // Stored as Legacy, reflashed on the same FICR address to Current.
        let mut slots = [
            SlotState::Disconnected {
                addr: raw_addr,
                format: AdvFormat::Legacy,
                format_verified: false,
            },
            SlotState::NoAddr,
        ];

        {
            let _guard = set_watched_pending(&[Address::random(raw_addr)]);
            PENDING_ADV_SEEN.reset();
            PERIPHERAL_FOUND.reset();
            // Unwatched peripheral in the same batch must not preempt the watched target.
            ScanHandler.on_adv_packets(
                [
                    (Address::random(other_addr), &legacy[..], false),
                    (Address::random(raw_addr), &current[..], false),
                ]
                .into_iter(),
            );
            assert_eq!(PERIPHERAL_FOUND.try_take(), None);
            let seen = PENDING_ADV_SEEN.try_take().unwrap();
            assert_eq!(seen, (raw_addr, 0, AdvFormat::Current));

            let updates = reconcile_verified_peripheral(&mut slots, seen.0, seen.1, seen.2);
            assert_eq!(updates.len(), 1);
            assert_eq!(
                (
                    updates[0].peer_id,
                    updates[0].is_valid,
                    updates[0].address,
                    updates[0].legacy
                ),
                (0, true, raw_addr, false)
            );
            assert_eq!(
                slots[0],
                SlotState::Disconnected {
                    addr: raw_addr,
                    format: AdvFormat::Current,
                    format_verified: true,
                }
            );
        }

        // Session ends and peripheral is restored back to stock (Legacy) on the same address.
        slots[0] = SlotState::Disconnected {
            addr: raw_addr,
            format: AdvFormat::Current,
            format_verified: false,
        };
        {
            let _guard = set_watched_pending(&[Address::random(raw_addr)]);
            PENDING_ADV_SEEN.reset();
            ScanHandler.on_adv_packets(core::iter::once((Address::random(raw_addr), &legacy[..], false)));
            let seen = PENDING_ADV_SEEN.try_take().unwrap();
            assert_eq!(seen, (raw_addr, 0, AdvFormat::Legacy));

            let updates = reconcile_verified_peripheral(&mut slots, seen.0, seen.1, seen.2);
            assert_eq!(updates.len(), 1);
            assert!(updates[0].legacy);
            assert_eq!(
                slots[0],
                SlotState::Disconnected {
                    addr: raw_addr,
                    format: AdvFormat::Legacy,
                    format_verified: true,
                }
            );
        }

        // ADV_DIRECT_IND carries no AD data and is also sent by stock legacy peripherals:
        // it must never flip a stored Legacy slot to Current or verify a format on its own.
        slots[0] = SlotState::Disconnected {
            addr: raw_addr,
            format: AdvFormat::Legacy,
            format_verified: false,
        };
        {
            let _guard = set_watched_pending(&[Address::random(raw_addr)]);
            PENDING_ADV_SEEN.reset();
            PERIPHERAL_FOUND.reset();
            ScanHandler.on_adv_packets(
                [
                    (Address::random(raw_addr), &[][..], true),
                    (Address::random(raw_addr), &current[..], true),
                ]
                .into_iter(),
            );
            assert_eq!(PENDING_ADV_SEEN.try_take(), None);
            assert_eq!(PERIPHERAL_FOUND.try_take(), None);
            assert_eq!(
                slots[0],
                SlotState::Disconnected {
                    addr: raw_addr,
                    format: AdvFormat::Legacy,
                    format_verified: false,
                }
            );

            // Once the legacy peripheral falls back to undirected advertising, Legacy is kept.
            ScanHandler.on_adv_packets(core::iter::once((Address::random(raw_addr), &legacy[..], false)));
            let seen = PENDING_ADV_SEEN.try_take().unwrap();
            assert_eq!(seen, (raw_addr, 0, AdvFormat::Legacy));
            let updates = reconcile_verified_peripheral(&mut slots, seen.0, seen.1, seen.2);
            assert!(updates.is_empty());
            assert_eq!(
                slots[0],
                SlotState::Disconnected {
                    addr: raw_addr,
                    format: AdvFormat::Legacy,
                    format_verified: true,
                }
            );
        }

        // Likewise, ADV_DIRECT_IND alone does not establish Current until decodable AD data arrives.
        slots[0] = SlotState::Disconnected {
            addr: raw_addr,
            format: AdvFormat::Current,
            format_verified: false,
        };
        {
            let _guard = set_watched_pending(&[Address::random(raw_addr)]);
            PENDING_ADV_SEEN.reset();
            ScanHandler.on_adv_packets(core::iter::once((Address::random(raw_addr), &[][..], true)));
            assert_eq!(PENDING_ADV_SEEN.try_take(), None);

            ScanHandler.on_adv_packets(core::iter::once((Address::random(raw_addr), &current[..], false)));
            let seen = PENDING_ADV_SEEN.try_take().unwrap();
            assert_eq!(seen, (raw_addr, 0, AdvFormat::Current));
            let updates = reconcile_verified_peripheral(&mut slots, seen.0, seen.1, seen.2);
            assert!(updates.is_empty());
            assert_eq!(
                slots[0],
                SlotState::Disconnected {
                    addr: raw_addr,
                    format: AdvFormat::Current,
                    format_verified: true,
                }
            );
        }
    }

    #[test]
    fn runtime_reconnect_preserves_verified_format_until_discovery_failure_or_clear() {
        let raw_addr = [1, 2, 3, 4, 5, 0xC6];

        // First-ever boot or cleared storage keeps passive scan discovery (`NoAddr`).
        assert_eq!(slot_state_from_peer(None), SlotState::NoAddr);
        assert_eq!(
            slot_state_from_peer(Some(PeerAddress::new(0, false, raw_addr))),
            SlotState::NoAddr
        );

        // Persisted valid peer starts unverified on cold boot so a reflashed peripheral cannot
        // stay pinned to a stale codec; once verified, runtime disconnects stay verified so
        // central connects directly to the peripheral's 10s directed advertisement.
        for format in [AdvFormat::Current, AdvFormat::Legacy] {
            let peer = PeerAddress::new_with_format(0, true, raw_addr, format);
            assert_eq!(
                slot_state_from_peer(Some(peer)),
                SlotState::Disconnected {
                    addr: raw_addr,
                    format,
                    format_verified: false,
                }
            );

            // Normal runtime disconnect preserves verified format across reconnects.
            let connected = SlotState::Connected { addr: raw_addr, format };
            assert_eq!(
                on_session_ended(connected, SessionEnd::Disconnected, false),
                SlotState::Disconnected {
                    addr: raw_addr,
                    format,
                    format_verified: true,
                }
            );

            // GATT discovery failure, codec rejection, or auth rejection triggers re-verification.
            assert_eq!(
                on_session_ended(connected, SessionEnd::ReverifyFormat, false),
                SlotState::Disconnected {
                    addr: raw_addr,
                    format,
                    format_verified: false,
                }
            );

            // Explicit ClearPeer resets the slot to NoAddr for fresh passive discovery.
            assert_eq!(
                on_session_ended(connected, SessionEnd::Disconnected, true),
                SlotState::NoAddr
            );
        }
    }

    #[test]
    fn codec_mismatch_rejects_cross_format_and_central_only_notifications() {
        use rmk_types::battery::BatteryStatus;

        use crate::event::KeyboardEvent;
        use crate::split::SPLIT_MESSAGE_MAX_SIZE;

        let mut buf = [0u8; SPLIT_MESSAGE_MAX_SIZE];
        let status = BatteryStatus::Unavailable;

        // Valid peripheral -> central frames succeed under their matching codec.
        let current_key = postcard::to_slice(&SplitMessage::Key(KeyboardEvent::key(1, 2, true)), &mut buf).unwrap();
        assert!(matches!(
            decode_central_notification(current_key, false),
            Ok(SplitMessage::Key(_))
        ));
        let current_batt = postcard::to_slice(&SplitMessage::BatteryStatus(status.into()), &mut buf).unwrap();
        assert!(matches!(
            decode_central_notification(current_batt, false),
            Ok(SplitMessage::BatteryStatus(_))
        ));
        // Current BatteryStatus sent to Legacy codec fails decoding.
        assert!(matches!(
            decode_central_notification(current_batt, true),
            Err(SplitDriverError::DeserializeError)
        ));
        assert!(matches!(
            decode_central_notification(&[0, 1, 0, 1, 2], true),
            Ok(SplitMessage::Key(_))
        ));
        assert!(matches!(
            decode_central_notification(&[8, 1, 73], true),
            Ok(SplitMessage::BatteryStatus(_))
        ));

        // Stock Legacy BatteryState frames (variant 8) and central-only variants fail Current codec.
        for legacy_batt in [&[8, 0][..], &[8, 1, 73][..], &[8, 2][..]] {
            assert!(matches!(
                decode_central_notification(legacy_batt, false),
                Err(SplitDriverError::DeserializeError)
            ));
        }
        for central_only in [SplitMessage::LedState(true), SplitMessage::SleepState(false)] {
            let bytes = postcard::to_slice(&central_only, &mut buf).unwrap();
            assert!(matches!(
                decode_central_notification(bytes, false),
                Err(SplitDriverError::DeserializeError)
            ));
        }
    }

    #[test]
    fn unavailable_verified_peer_alternates_with_discovery_and_verification() {
        let addr_a = [1, 2, 3, 4, 5, 0xC6];
        let addr_b = [9, 8, 7, 6, 5, 0xC4];
        let verified_a = SlotState::Disconnected {
            addr: addr_a,
            format: AdvFormat::Current,
            format_verified: true,
        };
        let unverified_b = SlotState::Disconnected {
            addr: addr_b,
            format: AdvFormat::Legacy,
            format_verified: false,
        };

        // Single verified slot always reconnects directly, even after a timeout.
        assert_eq!(
            next_central_action(&[verified_a], false, false),
            CentralAction::ConnectVerified
        );
        assert_eq!(
            next_central_action(&[verified_a], false, true),
            CentralAction::ConnectVerified
        );

        // Verified slot + NoAddr slot: tries fast connect first, then yields a discovery turn
        // when awake, but avoids scanning for NoAddr while asleep.
        let mixed_no_addr = [verified_a, SlotState::NoAddr];
        assert_eq!(
            next_central_action(&mixed_no_addr, false, false),
            CentralAction::ConnectVerified
        );
        assert_eq!(
            next_central_action(&mixed_no_addr, false, true),
            CentralAction::DiscoverNew
        );
        assert_eq!(
            next_central_action(&mixed_no_addr, true, true),
            CentralAction::ConnectVerified
        );

        // Verified slot + unverified slot: alternates fast connect with format verification.
        let mixed_unverified = [verified_a, unverified_b];
        assert_eq!(
            next_central_action(&mixed_unverified, false, false),
            CentralAction::ConnectVerified
        );
        assert_eq!(
            next_central_action(&mixed_unverified, false, true),
            CentralAction::VerifyFormats
        );
    }

    #[test]
    fn clear_peer_is_captured_during_discovery_and_clears_verified_slot() {
        use embassy_futures::join::join;
        use embassy_futures::select::{Either3, select3};
        use embassy_sync::blocking_mutex::raw::NoopRawMutex;
        use embassy_sync::channel::Channel;
        use embassy_time::{Duration, Timer, with_timeout};

        use crate::event::{ClearPeerEvent, SubscribableEvent, publish_event};
        use crate::test_support::test_block_on;

        let _lock = SCAN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let addr_a = [1, 2, 3, 4, 5, 0xC6];
        let addr_b = [9, 8, 7, 6, 5, 0xC4];
        let format = AdvFormat::Current;
        let verified_a = SlotState::Disconnected {
            addr: addr_a,
            format,
            format_verified: true,
        };
        let verified_b = SlotState::Disconnected {
            addr: addr_b,
            format: AdvFormat::Legacy,
            format_verified: true,
        };

        test_block_on(async {
            let ended: Channel<NoopRawMutex, (usize, SessionEnd), 2> = Channel::new();
            let mut clear_peer_sub = if crate::CLEAR_PEER_EVENT_SUB_SIZE > 0 {
                Some(ClearPeerEvent::subscriber())
            } else {
                None
            };
            let _ = poll_pending_clear_peer(&mut clear_peer_sub);
            let _ = take_peer_cleared(0);

            // Slot 0 is verified (offline) and Slot 1 is NoAddr on a deferred discovery turn.
            let mut slots = [verified_a, SlotState::NoAddr];
            let mut defer_verified = true;
            assert_eq!(
                next_central_action(&slots, false, defer_verified),
                CentralAction::DiscoverNew
            );

            PERIPHERAL_FOUND.reset();
            let discovery_wait = with_timeout(
                Duration::from_secs(30),
                select3(
                    PERIPHERAL_FOUND.wait(),
                    ended.ready_to_receive(),
                    wait_clear_peer(&mut clear_peer_sub),
                ),
            );
            let trigger_clear = async {
                Timer::after_millis(50).await;
                publish_event(ClearPeerEvent);
            };
            let (event, ()) = join(discovery_wait, trigger_clear).await;
            assert!(matches!(event, Ok(Either3::Third(()))));
            mark_peers_cleared();
            assert!(take_peer_cleared(0));

            let mut flags = [true, true];
            let cleared = reconcile_clear_peer(&mut slots, &mut flags, &mut defer_verified);
            assert_eq!(cleared.as_slice(), &[0, 1]);
            assert_eq!(slots, [SlotState::NoAddr, SlotState::NoAddr]);
            assert_eq!(flags, [false, false]);
            assert!(!defer_verified);
            assert_eq!(
                next_central_action(&slots, false, defer_verified),
                CentralAction::DiscoverNew
            );

            // Connected slots stay Connected until their session ends, then transition to NoAddr.
            let connected_a = SlotState::Connected { addr: addr_a, format };
            let mut slots = [connected_a, verified_b];
            let mut flags = [true, true];
            let mut defer_verified = true;
            let cleared = reconcile_clear_peer(&mut slots, &mut flags, &mut defer_verified);
            assert_eq!(cleared.as_slice(), &[1]);
            assert_eq!(slots, [connected_a, SlotState::NoAddr]);
            assert_eq!(flags, [true, false]);
            assert!(!defer_verified);
            slots[0] = on_session_ended(slots[0], SessionEnd::Disconnected, flags[0]);
            assert_eq!(slots, [SlotState::NoAddr, SlotState::NoAddr]);

            // A ClearPeerEvent published between scan waits (e.g. during session.stop()) is
            // retained by the persistent subscriber and drained at the top of the next loop.
            publish_event(ClearPeerEvent);
            assert!(poll_pending_clear_peer(&mut clear_peer_sub));
            mark_peers_cleared();
            assert!(take_peer_cleared(0));
        });
    }
}
