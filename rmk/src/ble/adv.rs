//! Every advertisement RMK sends, in one place.

use embassy_sync::blocking_mutex::raw::RawMutex;
use embassy_time::{Duration, with_timeout};
use trouble_host::prelude::appearance::human_interface_device::KEYBOARD;
use trouble_host::prelude::service::{BATTERY, HUMAN_INTERFACE_DEVICE};
use trouble_host::prelude::*;

use crate::ble::ExtAdvCmds;

/// Company identifier marking an advertisement as RMK's own.
const RMK_ADV_COMPANY_ID: u16 = 0x5253;
/// Company identifier stock RMK split peripherals advertise under.
const LEGACY_COMPANY_ID: u16 = 0xe118;
/// The split service UUID stock peripherals advertise, in little-endian order.
const LEGACY_SPLIT_SERVICE_UUID: [u8; 16] = [
    0x46, 0x99, 0x65, 0x98, 0x36, 0x35, 0x0a, 0xbf, 0x07, 0x4b, 0xe5, 0x18, 0xaa, 0xfb, 0xd5, 0x4d,
];

// First payload byte of an RMK advertisement, naming the kind. This is wire
// format between two RMK devices: append kinds, never renumber.
const SPLIT_PERIPHERAL: u8 = 0;
const DONGLE_SEEKING: u8 = 1;

/// The advertisement wire format a split peripheral answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdvFormat {
    /// Current RMK advertisement (`0x5253` manufacturer data).
    Current,
    /// Stock RMK advertisement (split service UUID + `0xe118` manufacturer data).
    Legacy,
}

/// An advertisement, named for the peer meant to answer it.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(crate) enum Adv<'a> {
    /// A peer that already knows us: ADV_DIRECT_IND carries no data, only this address.
    Directed(Address),
    /// Any BLE host, which finds us as a standard HID keyboard; `fast` shortens the interval.
    Host { name: &'a str, fast: bool },
    /// The split central that owns peripheral `id`.
    SplitPeripheral { id: u8 },
    /// An RMK dongle whose pairing window is open.
    DongleSeeking,
}

impl Adv<'_> {
    /// Encode into `buf`, which the returned advertisement borrows.
    fn build<'b>(&self, buf: &'b mut [u8; 31]) -> Result<Advertisement<'b>, Error> {
        let adv_data: &[AdStructure] = match *self {
            Self::Directed(peer) => return Ok(Advertisement::ConnectableNonscannableDirected { peer }),
            Self::Host { name, .. } => &[
                AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
                AdStructure::CompleteServiceUuids16(&[BATTERY.to_le_bytes(), HUMAN_INTERFACE_DEVICE.to_le_bytes()]),
                AdStructure::CompleteLocalName(name.as_bytes()),
                AdStructure::Unknown {
                    ty: 0x19, // Appearance, which trouble-host has no variant for
                    data: &KEYBOARD.to_le_bytes(),
                },
            ],
            // The two kinds below name themselves to another RMK device and nothing
            // else, undiscoverable: only RMK should act on these, and no host should
            // list them.
            Self::SplitPeripheral { id } => &[
                AdStructure::Flags(BR_EDR_NOT_SUPPORTED),
                AdStructure::ManufacturerSpecificData {
                    company_identifier: RMK_ADV_COMPANY_ID,
                    payload: &[SPLIT_PERIPHERAL, id],
                },
            ],
            Self::DongleSeeking => &[
                AdStructure::Flags(BR_EDR_NOT_SUPPORTED),
                AdStructure::ManufacturerSpecificData {
                    company_identifier: RMK_ADV_COMPANY_ID,
                    payload: &[DONGLE_SEEKING],
                },
            ],
        };
        let len = AdStructure::encode_slice(adv_data, &mut buf[..])?;
        Ok(Advertisement::ConnectableScannableUndirected {
            adv_data: &buf[..len],
            scan_data: &[],
        })
    }

    /// Read an RMK advertisement out of a scan report, or `None` if the report
    /// is not one of ours.
    pub(crate) fn decode(adv_data: &[u8]) -> Option<Adv<'static>> {
        Self::decode_report(adv_data).map(|(adv, _)| adv)
    }

    /// Read an RMK advertisement together with the wire format it used.
    pub(crate) fn decode_report(adv_data: &[u8]) -> Option<(Adv<'static>, AdvFormat)> {
        let mut rest = adv_data;
        let mut legacy_service = false;
        let mut legacy_id = None;
        while !rest.is_empty() {
            // Every AD structure is a length byte covering the type byte and the data.
            let (&len, tail) = rest.split_first()?;
            let (structure, tail) = tail.split_at_checked(len as usize)?;
            rest = tail;
            match structure {
                // 0xFF is manufacturer-specific data: company id (little-endian), then payload.
                [0xFF, lo, hi, payload @ ..] => {
                    let company = u16::from_le_bytes([*lo, *hi]);
                    if company == RMK_ADV_COMPANY_ID {
                        return match payload {
                            [SPLIT_PERIPHERAL, id] => Some((Adv::SplitPeripheral { id: *id }, AdvFormat::Current)),
                            [DONGLE_SEEKING] => Some((Adv::DongleSeeking, AdvFormat::Current)),
                            // A kind only a newer firmware knows.
                            _ => None,
                        };
                    }
                    if company == LEGACY_COMPANY_ID
                        && let [id] = payload
                    {
                        legacy_id = Some(*id);
                    }
                }
                // 0x06/0x07: incomplete/complete list of 128-bit service UUIDs.
                [ty, uuids @ ..]
                    if (*ty == 0x06 || *ty == 0x07)
                        && uuids.as_chunks::<16>().0.contains(&LEGACY_SPLIT_SERVICE_UUID) =>
                {
                    legacy_service = true;
                }
                _ => {}
            }
        }
        if legacy_service && let Some(id) = legacy_id {
            Some((Adv::SplitPeripheral { id }, AdvFormat::Legacy))
        } else {
            None
        }
    }

    /// All variants use legacy PDUs, which require the 1M primary PHY.
    fn params(&self) -> AdvertisementParameters {
        let interval = match self {
            Self::Host { fast: false, .. } => Duration::from_millis(200),
            _ => Duration::from_millis(50),
        };
        AdvertisementParameters {
            primary_phy: PhyKind::Le1M,
            secondary_phy: PhyKind::Le1M,
            tx_power: TxPower::Plus8dBm,
            interval_min: interval,
            interval_max: interval,
            ..Default::default()
        }
    }
}

/// Advertise with an optional local address override and accept a connection within `timeout`.
/// The timeout includes controller setup.
pub(crate) async fn advertise<'a, 'b, C: Controller + ExtAdvCmds, const ATT: usize, const CONN: usize>(
    peripheral: &mut Peripheral<'a, C, DefaultPacketPool>,
    server: &'b AttributeServer<'_, impl RawMutex, DefaultPacketPool, ATT, CONN>,
    adv: Adv<'_>,
    address: Option<BdAddr>,
    timeout: Duration,
) -> Result<GattConnection<'a, 'b, DefaultPacketPool>, BleHostError<C::Error>> {
    with_timeout(timeout, async {
        let mut buf = [0; 31];
        #[cfg(feature = "ext_adv")]
        let advertiser = {
            let sets = [AdvertisementSet {
                params: adv.params(),
                data: adv.build(&mut buf)?,
                address,
            }];
            let mut handles = AdvertisementSet::handles(&sets);
            peripheral.advertise_ext(&sets, &mut handles).await?
        };
        #[cfg(not(feature = "ext_adv"))]
        let advertiser = {
            let _ = address;
            peripheral.advertise(&adv.params(), adv.build(&mut buf)?).await?
        };
        let conn = advertiser.accept().await?;
        Ok(conn.with_attribute_server(server)?)
    })
    .await
    .map_err(|_| Error::Timeout)?
}

#[cfg(test)]
mod tests {
    use rmk_types::ble::BLE_ADV_NAME_MAX_LEN;
    use trouble_host::prelude::{Address, Advertisement, PhyKind};

    use super::{Adv, AdvFormat};

    #[test]
    fn legacy_advertisements_use_1m_and_fit_the_payload_budget() {
        // Where BLE_ADV_NAME_MAX_LEN comes from: this name fills the budget exactly.
        const LONGEST_NAME: &str = "0123456789abcdef";
        assert_eq!(LONGEST_NAME.len(), BLE_ADV_NAME_MAX_LEN);
        for adv in [
            Adv::Host {
                name: LONGEST_NAME,
                fast: false,
            },
            Adv::Host {
                name: LONGEST_NAME,
                fast: true,
            },
            Adv::Directed(Address::random([1, 2, 3, 4, 5, 0xC6])),
            Adv::SplitPeripheral { id: 0xFF },
            Adv::DongleSeeking,
        ] {
            assert!(adv.build(&mut [0; 31]).is_ok());
            assert_eq!(adv.params().primary_phy, PhyKind::Le1M);
        }
        assert!(
            Adv::Host {
                name: "0123456789abcdefg",
                fast: false,
            }
            .build(&mut [0; 31])
            .is_err()
        );
    }

    #[test]
    fn fast_and_slow_hosts_advertise_keyboard_discovery_data() {
        for fast in [false, true] {
            let adv = Adv::Host { name: "RMK", fast };
            let mut buf = [0; 31];
            let Advertisement::ConnectableScannableUndirected { adv_data, scan_data } = adv.build(&mut buf).unwrap()
            else {
                panic!("hosts must use undirected advertising");
            };
            assert_eq!(
                adv_data,
                [
                    2, 0x01, 0x06, 5, 0x03, 0x0F, 0x18, 0x12, 0x18, 4, 0x09, b'R', b'M', b'K', 3, 0x19, 0xC1, 0x03,
                ]
            );
            assert!(scan_data.is_empty());
            assert_eq!(
                adv.params().interval_min,
                embassy_time::Duration::from_millis(if fast { 50 } else { 200 })
            );
        }
    }

    #[test]
    fn every_rmk_kind_round_trips_through_an_advertisement() {
        for adv in [Adv::SplitPeripheral { id: 2 }, Adv::DongleSeeking] {
            let mut buf = [0; 31];
            adv.build(&mut buf).unwrap();
            assert_eq!(Adv::decode(&buf), Some(adv));
        }
    }

    #[test]
    fn decode_skips_preceding_structures() {
        // An 18-byte 128-bit service UUID list sits between the flags and the MSD.
        let mut data = [0u8; 27];
        data[..5].copy_from_slice(&[0x02, 0x01, 0x06, 0x11, 0x07]);
        data[21..].copy_from_slice(&[0x05, 0xFF, 0x53, 0x52, 0x00, 0x02]);
        assert_eq!(Adv::decode(&data), Some(Adv::SplitPeripheral { id: 2 }));
    }

    #[test]
    fn decode_rejects_foreign_unknown_and_malformed_reports() {
        // Another vendor's company id.
        assert_eq!(
            Adv::decode(&[0x02, 0x01, 0x04, 0x05, 0xFF, 0x4C, 0x00, 0x00, 0x02]),
            None
        );
        // A kind a newer firmware knows and this one does not.
        assert_eq!(Adv::decode(&[0x04, 0xFF, 0x53, 0x52, 0x7F]), None);
        // A length running past the end of the report.
        assert_eq!(Adv::decode(&[0x02, 0x01, 0x04, 0x09, 0xFF, 0x53]), None);
    }

    #[test]
    fn legacy_stock_split_advertisement_decodes_with_legacy_format() {
        // Exact layout from the stock peripheral's get_peri_advertiser:
        // Flags, ServiceUuids128(4dd5fbaa-18e5-4b07-bf0a-353698659946), company 0xe118 + [id].
        let data = [
            0x02, 0x01, 0x06, 0x11, 0x07, 70, 153, 101, 152, 54, 53, 10, 191, 7, 75, 229, 24, 170, 251, 213, 77, 0x04,
            0xFF, 0x18, 0xE1, 0x02,
        ];
        assert_eq!(
            Adv::decode_report(&data),
            Some((Adv::SplitPeripheral { id: 2 }, AdvFormat::Legacy))
        );
        assert_eq!(Adv::decode(&data), Some(Adv::SplitPeripheral { id: 2 }));
    }

    #[test]
    fn current_split_advertisement_decodes_with_current_format() {
        for id in [0, 2, 255] {
            let mut buf = [0; 31];
            let Advertisement::ConnectableScannableUndirected { adv_data, .. } =
                Adv::SplitPeripheral { id }.build(&mut buf).unwrap()
            else {
                panic!("split peripherals must use undirected advertising");
            };
            assert_eq!(
                Adv::decode_report(adv_data),
                Some((Adv::SplitPeripheral { id }, AdvFormat::Current))
            );
        }
    }

    #[test]
    fn legacy_split_advertisement_requires_both_uuid_and_company_id() {
        let mut wrong_uuid = [
            0x02, 0x01, 0x06, 0x11, 0x07, 70, 153, 101, 152, 54, 53, 10, 191, 7, 75, 229, 24, 170, 251, 213, 77, 0x04,
            0xFF, 0x18, 0xE1, 0x02,
        ];
        wrong_uuid[5] ^= 0xFF;
        assert_eq!(Adv::decode_report(&wrong_uuid), None);

        let wrong_company = [
            0x02, 0x01, 0x06, 0x11, 0x07, 70, 153, 101, 152, 54, 53, 10, 191, 7, 75, 229, 24, 170, 251, 213, 77, 0x04,
            0xFF, 0x18, 0xE2, 0x02,
        ];
        assert_eq!(Adv::decode_report(&wrong_company), None);

        // Stock firmware pads the 31-byte advertisement buffer; trailing zero
        // structures must not stop the decode.
        let mut padded = [0u8; 31];
        padded[..26].copy_from_slice(&wrong_company[..26]);
        padded[24] = 0xE1;
        assert_eq!(
            Adv::decode_report(&padded),
            Some((Adv::SplitPeripheral { id: 2 }, AdvFormat::Legacy))
        );
    }
}
