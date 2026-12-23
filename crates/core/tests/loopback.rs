//! End-to-end: controller <-> simulated device over the in-memory network.

use fieldlink_core::config::{DeviceConfig, DeviceEntry, SlotEntry};
use fieldlink_core::controller::{alarm_file_for, alarms_csv, load_alarm_file, save_alarm_file, Controller, DeviceState, Network};
use fieldlink_core::dcp;
use fieldlink_core::gsd::GsdFile;
use fieldlink_core::net::memory::MemoryHub;
use fieldlink_core::rpc::RPC_PORT;
use fieldlink_core::sim::{SimAlarm, SimConfig, SimDevice};
use fieldlink_core::trend::{SignalRef, Trend};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

fn wait_for(mut f: impl FnMut() -> bool, secs: u64) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn connect_exchange_and_release() {
    let xml = include_str!("../../../samples/GSDML-V2.35-FieldLink-SimDevice-20261217.xml");
    let gsd = GsdFile::parse(xml, "sim.xml").unwrap();
    let mut entry = DeviceEntry::new(&gsd, "DAP_1", "sim-dev-1", Ipv4Addr::new(192, 168, 0, 10));
    entry.reduction_ratio = 4; // 4 ms
    entry.slots = vec![
        SlotEntry::new(1, "IDM_DO16"),
        SlotEntry::new(2, "IDM_DI16"),
        SlotEntry::new(3, "IDM_AO4"),
        SlotEntry::new(4, "IDM_DIO32"),
    ];
    // Edit "Output range" (byte 2) of AO4's record 1 to 2 (+/-10 V).
    let rec = gsd.module("IDM_AO4").unwrap().submodules[0].records[0].clone();
    let mut data = entry.record_data(3, "IDM_AO4", 1, &rec);
    fieldlink_core::gsd::write_ref(&mut data, &rec.refs[1], 2.0);
    entry.set_record_data(3, "IDM_AO4", 1, &rec, data);
    assert!(entry.is_record_modified(3, "IDM_AO4", 1, 1));
    let cfg = DeviceConfig::resolve(&entry, std::slice::from_ref(&gsd)).unwrap();

    let hub = MemoryHub::new();
    // Device starts unnamed with a different IP: the test assigns name, controller sets IP.
    let sim = SimDevice::spawn(
        hub.port([2, 0, 0, 0, 0x10, 1]),
        hub.udp_socket(SocketAddrV4::new(Ipv4Addr::new(0, 0, 0, 0), RPC_PORT)),
        SimConfig {
            station_name: String::new(),
            ip: Ipv4Addr::new(0, 0, 0, 0),
            netmask: Ipv4Addr::new(0, 0, 0, 0),
            vendor_id: gsd.vendor_id,
            device_id: gsd.device_id,
            type_name: "sim".into(),
            instance: 1,
            report_instance: true,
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

    // DCP scan + name assignment
    let found = ctrl.dcp_identify(None, Duration::from_millis(300)).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].vendor_id, 0xFFF0);
    ctrl.dcp_set(found[0].mac, &[dcp::set_name("sim-dev-1", true)]).unwrap();
    assert_eq!(sim.station_name(), "sim-dev-1");

    ctrl.connect(0);
    let dev = ctrl.devices()[0].clone();
    let ok = wait_for(|| dev.state() == DeviceState::Running, 10);
    for l in ctrl.log_lines(0) {
        println!("{:8.3} {}", l.t, l.text);
    }
    assert!(ok, "state: {:?}", dev.state());

    // Outputs: DO16 slot 1 and DIO32 slot 4.
    dev.set_output(1, 1, 0, &[0xA5, 0x5A]).unwrap();
    dev.set_output(4, 1, 0, &[0, 0, 0x12, 0x34]).unwrap();
    // Loopback: the first input bytes (DI16 in slot 2) mirror the first output bytes (DO16).
    assert!(wait_for(|| dev.input(2, 1).map(|(d, iops)| d == vec![0xA5, 0x5A] && iops == 0x80).unwrap_or(false), 5));
    let (_, iocs) = dev.output(1, 1).unwrap();
    assert_eq!(iocs, 0x80);
    assert!(sim.is_connected());
    let log = sim.take_log();
    assert!(log.iter().any(|l| l.contains("record 1 written to 3/1: [01, 00, 02]")), "{log:?}");
    assert!(log.iter().any(|l| l.contains("record 2 written to 3/1: [3F, 80, 00, 00, FF, FB]")), "{log:?}");
    assert!(log.iter().any(|l| l.contains("record 1 written to 2/1: [00, 03, 21]")), "{log:?}");

    // Online write while running.
    ctrl.write_record(0, 3, 1, 1, &[0x01, 0x01, 0x03]).unwrap();
    assert!(sim.take_log().iter().any(|l| l.contains("record 1 written to 3/1: [01, 01, 03]")));

    // Alarms: line break appears on DI16 (slot 2) channel 3, then disappears.
    let diag = |appears| SimAlarm {
        high: false,
        alarm_type: 0,
        slot: 2,
        subslot: 1,
        channel_diag: Some((3, 0x0006, appears)),
        manufacturer_data: None,
    };
    sim.raise_alarm(&diag(true)).unwrap();
    assert!(wait_for(|| dev.active_diagnoses().len() == 1, 2));
    let d = &dev.active_diagnoses()[0];
    assert_eq!((d.slot, d.subslot, d.diag.channel, d.diag.error_type), (2, 1, 3, 6));
    let a = &ctrl.alarms()[0];
    assert_eq!(a.alarm.alarm_type, 0x0001);
    assert_eq!(a.alarm.module_ident, 0x10);
    assert!(wait_for(|| sim.take_log().iter().any(|l| l.contains("alarm ack received (block 0x8002)")), 2));

    sim.raise_alarm(&diag(false)).unwrap();
    assert!(wait_for(|| dev.active_diagnoses().is_empty() && ctrl.alarms().len() == 2, 2));
    assert_eq!(ctrl.alarms()[1].alarm.alarm_type, 0x000C);

    // Process alarm (high priority) with manufacturer data.
    sim.raise_alarm(&SimAlarm {
        high: true,
        alarm_type: 0x0002,
        slot: 4,
        subslot: 1,
        channel_diag: None,
        manufacturer_data: Some(vec![0xAB, 0xCD]),
    })
    .unwrap();
    assert!(wait_for(|| ctrl.alarm_count() == 3, 2));
    let p = &ctrl.alarms()[2].alarm;
    assert!(p.high);
    assert_eq!(p.usi, Some(0x0001));
    assert_eq!(p.data, vec![0xAB, 0xCD]);

    // Alarm history as CSV.
    assert_eq!(ctrl.alarms_since(1).len(), 2);
    assert_eq!(ctrl.alarms_since(3).len(), 0);
    let entries: Vec<_> = ctrl
        .alarms()
        .iter()
        .map(|a| a.to_entry(a.id + 10, 7, ctrl.devices()[a.device].cfg.station_name.clone(), format!("module, {}", a.alarm.slot)))
        .collect();
    let csv = alarms_csv(&entries);
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows.len(), 4, "{csv}");
    assert!(rows[0].starts_with("id,session,timestamp,time_s,device,priority,alarm_type,"));
    assert!(rows[1].starts_with("11,7,20"), "{}", rows[1]);
    let stamp = rows[1].split(',').nth(2).unwrap();
    assert_eq!(stamp.len(), "2026-12-17T23:59:59.123+01:00".len(), "{stamp}");
    assert!(rows[1].contains(",sim-dev-1,low,0x0001,diagnosis,2,0x0001,\"module, 2\",0x00000010,"), "{}", rows[1]);
    assert!(rows[1].ends_with(",0x8000,00 03 28 00 00 06,ch 3 in: line break (appears)"), "{}", rows[1]);
    assert!(rows[2].ends_with("ch 3 in: line break (disappears)"), "{}", rows[2]);
    assert!(rows[3].contains(",high,0x0002,process,4,"), "{}", rows[3]);
    assert!(rows[3].ends_with(",0x0001,AB CD,USI 0x0001: AB CD"), "{}", rows[3]);

    // Alarm history file next to the project.
    let dir = std::env::temp_dir().join(format!("fieldlink-alarms-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = alarm_file_for(&dir.join("plant.v2.flproj"));
    assert_eq!(file, dir.join("plant.v2.alarms.json"));
    assert!(load_alarm_file(&file).unwrap().is_empty(), "missing file = empty history");
    save_alarm_file(&file, &entries).unwrap();
    let back = load_alarm_file(&file).unwrap();
    assert_eq!(back, entries);
    assert_eq!(back[0].wall, entries[0].wall);
    assert_eq!(alarms_csv(&back), csv, "same CSV after the round trip");
    save_alarm_file(&file, &[]).unwrap();
    assert!(!file.exists(), "empty history removes the file");
    std::fs::write(&file, r#"{"format":"something-else","alarms":[]}"#).unwrap();
    assert!(load_alarm_file(&file).is_err());
    std::fs::remove_dir_all(&dir).unwrap();

    // Trend: DI16 second byte (looped back from DO16 = A5 5A) as a number and as bit 0.
    let mut trend = Trend::new();
    trend.set_period(Duration::from_millis(5));
    let di = dev.cfg.slots.iter().find(|s| s.slot == 2).unwrap().subslots[0].inputs[1].clone();
    let sig = |bit| SignalRef { device: 0, slot: 2, subslot: 1, output: false, offset: 1, item: di.clone(), bit };
    trend.add("DI".into(), sig(None));
    trend.add("DI.0".into(), sig(Some(0)));
    trend.attach(ctrl.clone());
    assert!(wait_for(|| trend.with_series(|s| s[0].points.len() >= 5), 2));
    dev.set_output(1, 1, 0, &[0x00, 0x01]).unwrap();
    assert!(wait_for(|| trend.with_series(|s| s[1].points.back().map(|p| p.1) == Some(1.0)), 2));
    trend.with_series(|s| {
        assert_eq!(s[0].points.front().unwrap().1, 0x5A as f64);
        assert_eq!(s[0].points.back().unwrap().1, 1.0);
    });

    ctrl.disconnect(0);
    // Not running any more: samples become gaps.
    assert!(wait_for(|| trend.with_series(|s| s[0].points.back().unwrap().1.is_nan()), 2));
    trend.detach();
    assert_eq!(dev.state(), DeviceState::Offline);
    assert!(wait_for(|| !sim.is_connected(), 2));
    ctrl.stop();
    sim.stop();
}

/// A PLC in STOP marks its outputs bad: that holds from before the connection on, and
/// switches with `set_outputs_valid`, while the inputs keep coming.
#[test]
fn outputs_marked_bad_while_invalid() {
    let xml = include_str!("../../../samples/GSDML-V2.35-FieldLink-SimDevice-20261217.xml");
    let gsd = GsdFile::parse(xml, "sim.xml").unwrap();
    let mut entry = DeviceEntry::new(&gsd, "DAP_1", "sim-dev-1", Ipv4Addr::new(192, 168, 0, 10));
    entry.reduction_ratio = 4;
    entry.slots = vec![SlotEntry::new(1, "IDM_DO16"), SlotEntry::new(2, "IDM_DI16")];
    let cfg = DeviceConfig::resolve(&entry, std::slice::from_ref(&gsd)).unwrap();
    let hub = MemoryHub::new();
    let sim = SimDevice::spawn(
        hub.port([2, 0, 0, 0, 0x10, 1]),
        hub.udp_socket(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, RPC_PORT)),
        SimConfig {
            station_name: "sim-dev-1".into(),
            ip: Ipv4Addr::UNSPECIFIED,
            netmask: Ipv4Addr::UNSPECIFIED,
            vendor_id: gsd.vendor_id,
            device_id: gsd.device_id,
            type_name: "sim".into(),
            instance: 1,
            report_instance: true,
        },
    );
    let ip = Ipv4Addr::new(192, 168, 0, 1);
    let net = Network { link: hub.port([2, 0, 0, 0, 0, 1]), udp: hub.udp_socket(SocketAddrV4::new(ip, RPC_PORT)), ip, station_name: "test-controller".into() };
    let ctrl = Controller::start(net, vec![cfg]).unwrap();
    let dev = ctrl.devices()[0].clone();
    let o = dev.layout.output.objects.iter().find(|o| o.slot == 1 && o.len == 2).unwrap();
    let (data, iops) = (o.offset, o.offset + o.len);

    dev.set_outputs_valid(false);
    dev.set_output(1, o.subslot, 0, &[0x12, 0x34]).unwrap();
    ctrl.connect_all();
    assert!(wait_for(|| dev.state() == DeviceState::Running, 10), "{:?}", dev.state());
    // The data arrives, still marked bad once running.
    let rx = dev.snapshot().rx_frames;
    assert!(wait_for(|| dev.snapshot().rx_frames > rx + 10, 5));
    assert_eq!((&sim.outputs()[data..data + 2], sim.outputs()[iops]), (&[0x12, 0x34][..], 0x00));

    dev.set_outputs_valid(true);
    assert!(wait_for(|| sim.outputs()[iops] == 0x80, 5));
    dev.set_outputs_valid(false);
    assert!(wait_for(|| sim.outputs()[iops] == 0x00, 5));
    assert_eq!(dev.state(), DeviceState::Running);
    ctrl.stop();
    sim.stop();
}
