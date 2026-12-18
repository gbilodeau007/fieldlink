//! Trend signals saved in the project: file round trip and lookup in the configuration.

use fieldlink_core::config::{DeviceConfig, DeviceEntry, Project, SlotEntry, TrendSettings, TrendSignal};
use fieldlink_core::gsd::GsdFile;
use fieldlink_core::trend::SignalRef;
use std::net::Ipv4Addr;

fn sig(device: &str, slot: u16, output: bool, item: &str, bit: Option<u16>) -> TrendSignal {
    TrendSignal { device: device.into(), slot, subslot: 1, output, item: item.into(), bit, hidden: false }
}

#[test]
fn save_load_and_resolve() {
    let xml = include_str!("../../../samples/GSDML-V2.35-FieldLink-SimDevice-20261217.xml");
    let gsd = GsdFile::parse(xml, "sim.xml").unwrap();
    let mut entry = DeviceEntry::new(&gsd, "DAP_1", "dev-a", Ipv4Addr::new(192, 168, 0, 10));
    entry.slots = vec![
        SlotEntry { slot: 1, module_id: "IDM_DIO32".into() },
        SlotEntry { slot: 2, module_id: "IDM_DI16".into() },
    ];
    let mut p = Project::default();
    p.devices.push(entry);
    p.trend = TrendSettings {
        signals: vec![
            sig("dev-a", 1, false, "Counter", None),
            sig("dev-a", 1, true, "Setpoint", None),
            TrendSignal { hidden: true, ..sig("dev-a", 2, false, "Inputs 8-15", Some(3)) },
            sig("dev-a", 2, false, "No such item", None),
            sig("other-device", 1, false, "Counter", None),
        ],
        period_ms: 20,
        window_s: 60.0,
        stacked: true,
        auto_y: false,
        y_min: -5.0,
        y_max: 5.0,
    };

    // File round trip.
    let path = std::env::temp_dir().join(format!("fieldlink-trend-{}.flproj", std::process::id()));
    p.save(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let back = Project::load(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(back.trend, p.trend);
    assert!(text.contains("\"trend\""), "{text}");

    // Old project files without a trend section still load, with defaults.
    let old = text.replace(&format!(",\n  \"trend\": {}", serde_json::to_string_pretty(&p.trend).unwrap().replace('\n', "\n  ")), "");
    assert!(!old.contains("\"trend\""), "test did not strip the trend section");
    let old: Project = serde_json::from_str(&old).unwrap();
    assert_eq!(old.trend, TrendSettings::default());

    // Lookup in the configuration.
    let cfg = DeviceConfig::resolve(&back.devices[0], std::slice::from_ref(&gsd)).unwrap();
    let cfgs = [&cfg];
    let r: Vec<Option<SignalRef>> = back.trend.signals.iter().map(|s| SignalRef::resolve(s, &cfgs)).collect();
    let counter = r[0].as_ref().unwrap();
    assert_eq!((counter.device, counter.slot, counter.offset, counter.output), (0, 1, 0, false));
    let setpoint = r[1].as_ref().unwrap();
    assert!(setpoint.output);
    let bit = r[2].as_ref().unwrap();
    assert_eq!((bit.offset, bit.bit), (1, Some(3)), "second DI byte, bit 3");
    assert!(r[3].is_none() && r[4].is_none(), "unknown item and unknown device are not found");

    // And back to the saved form.
    assert!(bit.to_saved("dev-a").same(&back.trend.signals[2]));
    assert_eq!(counter.label("dev-a"), "dev-a/1.1 Counter");
    assert_eq!(setpoint.label("dev-a"), "dev-a/1.1 Setpoint (out)");

    // Rename follows the device.
    let mut t = back.trend.clone();
    t.rename_device("dev-a", "dev-b");
    assert_eq!(t.signals.iter().filter(|s| s.device == "dev-b").count(), 4);
    assert_eq!(t.position(&sig("dev-b", 1, true, "Setpoint", None)), Some(1));
}
