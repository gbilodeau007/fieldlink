//! The RPC object UUID carries the device instance. Real devices reject a wrong one
//! with "unknown interface" (nca_s_unk_if), so the controller must use the instance
//! the device reports over DCP, and fall back to 1 and 0 when it reports none.

use fieldlink_core::config::{DeviceConfig, DeviceEntry, SlotEntry};
use fieldlink_core::controller::{Controller, DeviceState, Network};
use fieldlink_core::gsd::GsdFile;
use fieldlink_core::net::memory::MemoryHub;
use fieldlink_core::rpc::RPC_PORT;
use fieldlink_core::sim::{SimConfig, SimDevice};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

/// Connect to a simulated device with this instance; returns (connected, controller log).
fn connect_with(instance: u16, report_instance: bool) -> (bool, Vec<String>) {
    let xml = include_str!("../../../samples/GSDML-V2.35-FieldLink-SimDevice-20261217.xml");
    let gsd = GsdFile::parse(xml, "sim.xml").unwrap();
    let ip = Ipv4Addr::new(192, 168, 0, 10);
    let mut entry = DeviceEntry::new(&gsd, "DAP_1", "drive-1", ip);
    entry.slots = vec![SlotEntry::new(1, "IDM_DO16"), SlotEntry::new(2, "IDM_DI16")];
    let cfg = DeviceConfig::resolve(&entry, std::slice::from_ref(&gsd)).unwrap();

    let hub = MemoryHub::new();
    let _sim = SimDevice::spawn(
        hub.port([2, 0, 0, 0, 0x10, 1]),
        hub.udp_socket(SocketAddrV4::new(ip, RPC_PORT)),
        SimConfig {
            station_name: "drive-1".into(),
            ip,
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            vendor_id: gsd.vendor_id,
            device_id: gsd.device_id,
            type_name: "sim".into(),
            instance,
            report_instance,
        },
    );
    let ctrl_ip = Ipv4Addr::new(192, 168, 0, 1);
    let ctrl = Controller::start(
        Network {
            link: hub.port([2, 0, 0, 0, 0, 1]),
            udp: hub.udp_socket(SocketAddrV4::new(ctrl_ip, RPC_PORT)),
            ip: ctrl_ip,
            station_name: "test-controller".into(),
        },
        vec![cfg],
    )
    .unwrap();
    ctrl.connect(0);
    let dev = ctrl.devices()[0].clone();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(15) && !matches!(dev.state(), DeviceState::Running | DeviceState::Error(_)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ok = dev.state() == DeviceState::Running;
    let log: Vec<String> = ctrl.log_lines(0).into_iter().map(|l| l.text).collect();
    ctrl.disconnect(0);
    (ok, log)
}

#[test]
fn uses_the_instance_reported_over_dcp() {
    let (ok, log) = connect_with(7, true);
    assert!(ok, "{log:#?}");
    assert!(log.iter().any(|l| l.contains("instance 7")), "{log:#?}");
    assert!(!log.iter().any(|l| l.contains("rejected")), "no retries expected: {log:#?}");
}

#[test]
fn falls_back_when_the_instance_is_not_reported() {
    let (ok, log) = connect_with(0, false);
    assert!(ok, "{log:#?}");
    assert!(log.iter().any(|l| l.contains("instance not reported")), "{log:#?}");
    assert!(log.iter().any(|l| l.contains("rejected RPC object instance 1, trying 0")), "{log:#?}");
}

#[test]
fn reports_a_readable_reject_when_nothing_matches() {
    let (ok, log) = connect_with(42, false);
    assert!(!ok);
    assert!(
        log.iter().any(|l| l.contains("RPC reject 0x1C010003 (unknown interface")),
        "{log:#?}"
    );
}
