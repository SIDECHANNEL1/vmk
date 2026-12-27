#![no_std]
#![no_main]

mod keymap;
#[macro_use]
mod macros;

use defmt::{info, unwrap};
use defmt_rtt as _;
use embassy_executor::Spawner;
use embassy_nrf::gpio::{Input, Output, Pull};
use embassy_nrf::interrupt::{self, InterruptExt};
use embassy_nrf::mode::Async;
use embassy_nrf::peripherals::{RNG, SAADC, USBD};
use embassy_nrf::saadc::{self, AnyInput, Input as _, Saadc};
use embassy_nrf::usb::Driver;
use embassy_nrf::usb::vbus_detect::HardwareVbusDetect;
use embassy_nrf::{Peri, bind_interrupts, rng, usb};
use embassy_time::Duration;
use nrf_mpsl::Flash;
use nrf_sdc::mpsl::MultiprotocolServiceLayer;
use nrf_sdc::{self as sdc, mpsl};
use panic_probe as _;
use rmk::ble::{BleTransport, SDC_PACKET_SIZE, SDC_RX_BUFFERS, SDC_TX_BUFFERS};
use rmk::config::{
    BehaviorConfig, BleBatteryConfig, DeviceConfig, LockConfig, PositionalConfig, RmkConfig, StorageConfig,
};
use rmk::debounce::asymmetric_debouncer::AsymmetricDebouncer;
use rmk::host::HostService;
use rmk::input_device::adc::{AnalogEventType, NrfAdc};
use rmk::input_device::battery::BatteryProcessor;
use rmk::input_device::rotary_encoder::RotaryEncoder;
use rmk::keyboard::Keyboard;
use rmk::matrix::Matrix;
use rmk::processor::builtin::wpm::WpmProcessor;
use rmk::split::PeripheralMatrixConfig;
use rmk::types::morse::{MorseMode, MorseProfile};
use rmk::usb::UsbTransport;
use rmk::watchdog::Nrf52Watchdog;
use rmk::{KeymapData, initialize_keymap_and_storage, run_all};
use static_cell::StaticCell;

const RYNK_UNLOCK_KEYS: &[(u8, u8)] = &[(0, 0), (0, 5)];

bind_interrupts!(struct Irqs {
    USBD => usb::InterruptHandler<USBD>;
    SAADC => saadc::InterruptHandler;
    RNG => rng::InterruptHandler<RNG>;
    EGU0_SWI0 => nrf_sdc::mpsl::LowPrioInterruptHandler;
    CLOCK_POWER => nrf_sdc::mpsl::ClockInterruptHandler, usb::vbus_detect::InterruptHandler;
    RADIO => nrf_sdc::mpsl::HighPrioInterruptHandler;
    TIMER0 => nrf_sdc::mpsl::HighPrioInterruptHandler;
    RTC0 => nrf_sdc::mpsl::HighPrioInterruptHandler;
});

#[embassy_executor::task]
async fn mpsl_task(mpsl: &'static MultiprotocolServiceLayer<'static>) -> ! {
    mpsl.run().await
}

fn build_sdc<'d, const N: usize>(
    p: nrf_sdc::Peripherals<'d>,
    rng: &'d mut rng::Rng<Async>,
    mpsl: &'d MultiprotocolServiceLayer,
    mem: &'d mut sdc::Mem<N>,
) -> Result<nrf_sdc::SoftdeviceController<'d>, nrf_sdc::Error> {
    sdc::Builder::new()?
        .support_central()
        .support_adv()
        .support_peripheral()
        .support_dle_peripheral()
        .support_dle_central()
        .support_phy_update_central()
        .support_phy_update_peripheral()
        .support_le_2m_phy()
        .central_count(1)?
        .peripheral_count(rmk::ble::NUM_HOST_LINKS as u8)?
        .buffer_cfg(
            SDC_PACKET_SIZE as u16,
            SDC_PACKET_SIZE as u16,
            SDC_TX_BUFFERS,
            SDC_RX_BUFFERS,
        )?
        .build(p, rng, mpsl, mem)
}

fn init_adc(adc_pin: AnyInput, adc: Peri<'static, SAADC>) -> Saadc<'static, 1> {
    let config = saadc::Config::default();
    let channel_cfg = saadc::ChannelConfig::single_ended(adc_pin.degrade_saadc());
    interrupt::SAADC.set_priority(interrupt::Priority::P3);
    saadc::Saadc::new(adc, Irqs, config, [channel_cfg])
}

fn ble_addr() -> [u8; 6] {
    let ficr = embassy_nrf::pac::FICR;
    let high = u64::from(ficr.deviceid(1).read());
    let addr = high << 32 | u64::from(ficr.deviceid(0).read());
    let addr = addr | 0x0000_c000_0000_0000;
    unwrap!(addr.to_le_bytes()[..6].try_into())
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    info!("VMK Cornix central (left) booting");
    let mut nrf_config = embassy_nrf::config::Config::default();
    nrf_config.dcdc.reg0_voltage = Some(embassy_nrf::config::Reg0Voltage::_3V3);
    nrf_config.dcdc.reg0 = true;
    nrf_config.dcdc.reg1 = true;
    let p = embassy_nrf::init(nrf_config);

    let mpsl_p = mpsl::Peripherals::new(p.RTC0, p.TIMER0, p.TEMP, p.PPI_CH19, p.PPI_CH30, p.PPI_CH31);
    let lfclk_cfg = mpsl::raw::mpsl_clock_lfclk_cfg_t {
        source: mpsl::raw::MPSL_CLOCK_LF_SRC_RC as u8,
        rc_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_CTIV as u8,
        rc_temp_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_TEMP_CTIV as u8,
        accuracy_ppm: 500,
        skip_wait_lfclk_started: mpsl::raw::MPSL_DEFAULT_SKIP_WAIT_LFCLK_STARTED != 0,
    };
    static MPSL: StaticCell<MultiprotocolServiceLayer> = StaticCell::new();
    static SESSION_MEM: StaticCell<mpsl::SessionMem<1>> = StaticCell::new();
    let mpsl = MPSL.init(unwrap!(mpsl::MultiprotocolServiceLayer::with_timeslots(
        mpsl_p,
        Irqs,
        lfclk_cfg,
        SESSION_MEM.init(mpsl::SessionMem::new()),
    )));
    spawner.spawn(mpsl_task(&*mpsl).unwrap());

    let sdc_p = sdc::Peripherals::new(
        p.PPI_CH17, p.PPI_CH18, p.PPI_CH20, p.PPI_CH21, p.PPI_CH22, p.PPI_CH23, p.PPI_CH24, p.PPI_CH25, p.PPI_CH26,
        p.PPI_CH27, p.PPI_CH28, p.PPI_CH29,
    );
    let mut rng = rng::Rng::new(p.RNG, Irqs);
    let mut sdc_mem = sdc::Mem::<
        {
            rmk::ble::calculate_sdc_memory_size(
                1,
                rmk::ble::NUM_HOST_LINKS,
                SDC_PACKET_SIZE,
                SDC_TX_BUFFERS,
                SDC_RX_BUFFERS,
            )
        },
    >::new();
    let sdc = unwrap!(build_sdc(sdc_p, &mut rng, mpsl, &mut sdc_mem));

    let driver = Driver::new(p.USBD, Irqs, HardwareVbusDetect::new(Irqs));
    let flash = Flash::take(mpsl, p.NVMC);

    // Cornix LP left matrix (col2row): 4 rows x 7 cols.
    let (row_pins, col_pins) = config_matrix_pins_nrf!(
        peripherals: p,
        input: [P0_30, P0_31, P0_29, P0_02],
        output: [P0_28, P0_03, P1_10, P1_11, P1_13, P0_09, P0_10]
    );

    // Left EC11 rotary encoder (id 0): A = P1.04, B = P1.06, pull-up, 4 steps per detent.
    let pin_a = Input::new(p.P1_04, Pull::Up);
    let pin_b = Input::new(p.P1_06, Pull::Up);
    let mut encoder = RotaryEncoder::with_resolution(pin_a, pin_b, 4, false, 0);

    // Battery voltage divider on P0.05 (AIN3): 2.0M measured / 2.806M total (2.0M + 806k).
    let saadc = init_adc(p.P0_05.degrade_saadc(), p.SAADC);
    saadc.calibrate().await;

    let device_config = DeviceConfig {
        vid: 0x4c4b,
        pid: 0x434e,
        manufacturer: "hauntedfail",
        product_name: "VMK Cornix",
        ..Default::default()
    };
    let storage_config = StorageConfig {
        start_addr: 0xD4000,
        num_sectors: 32,
        ..Default::default()
    };
    let rmk_config = RmkConfig {
        device_config,
        lock_config: LockConfig {
            unlock_keys: RYNK_UNLOCK_KEYS,
            insecure: false,
            write_requires_unlock: true,
        },
        ble_battery_config: BleBatteryConfig::default(),
        storage_config,
        ..Default::default()
    };

    let mut keymap_data = KeymapData::new_with_encoder(keymap::get_default_keymap(), keymap::get_default_encoder_map());
    let mut behavior_config = BehaviorConfig::default();
    behavior_config.tri_layer = Some([1, 2, 3]);
    // LT_PROFILE (0): capture subsequent keys while undecided (`PermissiveHold`), 200 ms term & quick-tap.
    unwrap!(
        behavior_config.morse.profiles.push(
            MorseProfile::new(Some(false), Some(MorseMode::PermissiveHold), Some(200), Some(200))
                .with_quick_tap_timeout_ms(Some(200)),
        )
    );
    // MT_PROFILE (1): immediate hold on chord press (`HoldOnOtherPress`), 200 ms term & quick-tap.
    unwrap!(
        behavior_config.morse.profiles.push(
            MorseProfile::new(Some(false), Some(MorseMode::HoldOnOtherPress), Some(200), Some(200))
                .with_quick_tap_timeout_ms(Some(200)),
        )
    );
    let key_config = PositionalConfig::default();
    let (keymap, mut storage) = initialize_keymap_and_storage(
        &mut keymap_data,
        flash,
        &storage_config,
        &mut behavior_config,
        &key_config,
    )
    .await;

    let mut matrix = Matrix::<_, _, _, 4, 7, true>::new(row_pins, col_pins, AsymmetricDebouncer::new());
    let mut keyboard = Keyboard::new(&keymap);
    let host_service = HostService::new(&keymap, &rmk_config);

    let mut adc_device = NrfAdc::new(saadc, [AnalogEventType::Battery], [0], Duration::from_secs(12), None);
    let mut batt_proc = const { BatteryProcessor::new(2000000, 2806000) };
    let mut wpm_processor = WpmProcessor::new();

    let mut usb_transport =
        UsbTransport::new(driver, rmk_config.device_config.clone()).with_host_service(&host_service);
    // Right half covers global cols 7..14 on rows 0..4.
    let mut ble_transport = BleTransport::new(
        sdc,
        ble_addr(),
        rmk_config,
        [PeripheralMatrixConfig {
            rows: 4,
            cols: 7,
            row_offset: 0,
            col_offset: 7,
        }],
    )
    .with_host_service(&host_service);

    let mut watchdog_runner = Nrf52Watchdog::default_runner(p.WDT);

    run_all!(
        matrix,
        encoder,
        adc_device,
        storage,
        usb_transport,
        ble_transport,
        wpm_processor,
        batt_proc,
        keyboard,
        watchdog_runner
    )
    .await;
}
