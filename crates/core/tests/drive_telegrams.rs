//! Drive-style devices: a module with a fixed Module Access Point and telegrams the
//! user plugs into selectable subslots, all in a profile API (0x3A00) instead of API 0.

use fieldlink_core::config::{DeviceConfig, DeviceEntry, IoLayout};
use fieldlink_core::controller::{Controller, DeviceState, Network};
use fieldlink_core::gsd::GsdFile;
use fieldlink_core::net::memory::MemoryHub;
use fieldlink_core::rpc::RPC_PORT;
use fieldlink_core::sim::{SimConfig, SimDevice};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

/// A minimal drive description shaped like a speed-controlled drive's GSDML.
const DRIVE_GSDML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<ISO15745Profile>
  <ProfileBody>
    <DeviceIdentity VendorID="0xFFF0" DeviceID="0x0002">
      <InfoText TextId="T_Info"/>
      <VendorName Value="FieldLink Example"/>
    </DeviceIdentity>
    <DeviceFunction><Family MainFamily="Drives" ProductFamily="Test drive"/></DeviceFunction>
    <ApplicationProcess>
      <DeviceAccessPointList>
        <DeviceAccessPointItem ID="DAP" PhysicalSlots="0..1" ModuleIdentNumber="0x00000100" FixedInSlots="0" MinDeviceInterval="32" DNS_CompatibleName="testdrive">
          <ModuleInfo><Name TextId="T_Dap"/></ModuleInfo>
          <UseableModules>
            <ModuleItemRef ModuleItemTarget="IDM_SPEED" AllowedInSlots="1"/>
          </UseableModules>
          <VirtualSubmoduleList>
            <VirtualSubmoduleItem ID="DAP_SUB" SubmoduleIdentNumber="0x00000001" FixedInSubslots="1">
              <IOData/>
              <ModuleInfo><Name TextId="T_Dap"/></ModuleInfo>
            </VirtualSubmoduleItem>
          </VirtualSubmoduleList>
          <SystemDefinedSubmoduleList>
            <InterfaceSubmoduleItem ID="IF" SubmoduleIdentNumber="0x00008000" SubslotNumber="32768" TextId="T_If"/>
            <PortSubmoduleItem ID="P1" SubmoduleIdentNumber="0x00008001" SubslotNumber="32769" TextId="T_P1"/>
          </SystemDefinedSubmoduleList>
        </DeviceAccessPointItem>
      </DeviceAccessPointList>
      <ModuleList>
        <ModuleItem ID="IDM_SPEED" ModuleIdentNumber="0x00011380" PhysicalSubslots="1 2 3">
          <ModuleInfo><Name TextId="T_Speed"/></ModuleInfo>
          <UseableSubmodules>
            <SubmoduleItemRef SubmoduleItemTarget="IDS_MAP" AllowedInSubslots="1" FixedInSubslots="1"/>
            <SubmoduleItemRef SubmoduleItemTarget="IDS_EMPTY" AllowedInSubslots="2" UsedInSubslots="2"/>
            <SubmoduleItemRef SubmoduleItemTarget="IDS_SAFE" AllowedInSubslots="2"/>
            <SubmoduleItemRef SubmoduleItemTarget="IDS_TEL1" AllowedInSubslots="3"/>
            <SubmoduleItemRef SubmoduleItemTarget="IDS_TEL2" AllowedInSubslots="3"/>
          </UseableSubmodules>
        </ModuleItem>
      </ModuleList>
      <SubmoduleList>
        <SubmoduleItem ID="IDS_MAP" SubmoduleIdentNumber="0x0000FFFF" API="14848">
          <IOData/>
          <ModuleInfo><Name TextId="T_Map"/></ModuleInfo>
        </SubmoduleItem>
        <SubmoduleItem ID="IDS_EMPTY" SubmoduleIdentNumber="0x0000FFFE" API="14848">
          <IOData/>
          <ModuleInfo><Name TextId="T_Empty"/></ModuleInfo>
        </SubmoduleItem>
        <SubmoduleItem ID="IDS_SAFE" SubmoduleIdentNumber="0x0000001E" API="14848" PROFIsafeSupported="1">
          <IOData>
            <Input><DataItem DataType="Unsigned16" TextId="T_Val"/></Input>
            <Output><DataItem DataType="Unsigned16" TextId="T_Val"/></Output>
          </IOData>
          <ModuleInfo><Name TextId="T_Safe"/></ModuleInfo>
        </SubmoduleItem>
        <SubmoduleItem ID="IDS_TEL1" SubmoduleIdentNumber="0x00000001" API="14848">
          <IOData>
            <Input><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/></Input>
            <Output><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/></Output>
          </IOData>
          <ModuleInfo><Name TextId="T_Tel1"/></ModuleInfo>
        </SubmoduleItem>
        <SubmoduleItem ID="IDS_TEL2" SubmoduleIdentNumber="0x00000002" API="14848">
          <IOData>
            <Input><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/></Input>
            <Output><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/><DataItem DataType="Unsigned16" TextId="T_Val"/></Output>
          </IOData>
          <ModuleInfo><Name TextId="T_Tel2"/></ModuleInfo>
        </SubmoduleItem>
      </SubmoduleList>
      <ExternalTextList>
        <PrimaryLanguage>
          <Text TextId="T_Info" Value="Test drive"/>
          <Text TextId="T_Dap" Value="Test drive DAP"/>
          <Text TextId="T_If" Value="Interface"/>
          <Text TextId="T_P1" Value="Port 1"/>
          <Text TextId="T_Speed" Value="Speed Drive"/>
          <Text TextId="T_Map" Value="Module Access Point"/>
          <Text TextId="T_Empty" Value="Empty"/>
          <Text TextId="T_Safe" Value="PROFIsafe telegram"/>
          <Text TextId="T_Tel1" Value="Standard telegram 1, PZD-2/2"/>
          <Text TextId="T_Tel2" Value="Standard telegram 2, PZD-4/4"/>
          <Text TextId="T_Val" Value="Value"/>
        </PrimaryLanguage>
      </ExternalTextList>
    </ApplicationProcess>
  </ProfileBody>
</ISO15745Profile>"#;

const API_DRIVE: u32 = 0x3A00;

fn drive_entry(gsd: &GsdFile) -> DeviceEntry {
    let mut e = DeviceEntry::new(gsd, "DAP", "drive-1", Ipv4Addr::new(192, 168, 0, 10));
    e.plug_module(gsd, 1, Some("IDM_SPEED"));
    e
}

#[test]
fn parses_selectable_telegrams() {
    let gsd = GsdFile::parse(DRIVE_GSDML, "drive.xml").unwrap();
    let m = gsd.module("IDM_SPEED").unwrap();
    // Only the Module Access Point is fixed; subslots 2 and 3 are chosen by the user.
    assert_eq!(m.submodules.len(), 1);
    assert_eq!(m.submodules[0].api, API_DRIVE);
    assert_eq!(m.selectable_subslots(), vec![2, 3]);
    assert_eq!(m.allowed_in(3), vec!["IDS_TEL1", "IDS_TEL2"]);
    assert!(gsd.submodule("IDS_SAFE").unwrap().profisafe);
    assert!(!gsd.submodule("IDS_TEL1").unwrap().profisafe);
}

#[test]
fn plugging_telegrams() {
    let gsd = GsdFile::parse(DRIVE_GSDML, "drive.xml").unwrap();
    let mut e = drive_entry(&gsd);
    // UsedInSubslots: the empty submodule is plugged in subslot 2 by default.
    assert_eq!(e.submodule_in(1, 2), Some("IDS_EMPTY"));
    assert_eq!(e.submodule_in(1, 3), None);

    e.plug_submodule(1, 3, Some("IDS_TEL1"));
    let cfg = DeviceConfig::resolve(&e, std::slice::from_ref(&gsd)).unwrap();
    let slot1 = cfg.slots.iter().find(|s| s.slot == 1).unwrap();
    let subs: Vec<(u16, u32, u32, usize, usize)> =
        slot1.subslots.iter().map(|s| (s.subslot, s.ident, s.api, s.input_len, s.output_len)).collect();
    assert_eq!(subs, vec![(1, 0xFFFF, API_DRIVE, 0, 0), (2, 0xFFFE, API_DRIVE, 0, 0), (3, 1, API_DRIVE, 4, 4)]);
    // The DAP stays in API 0.
    assert!(cfg.slots[0].subslots.iter().all(|s| s.api == 0));
    let layout = IoLayout::compute(&cfg).unwrap();
    assert_eq!(layout.output.object(1, 3).map(|o| (o.api, o.len)), Some((API_DRIVE, 4)));

    // A submodule the module does not allow in that subslot is ignored.
    e.plug_submodule(1, 2, Some("IDS_TEL1"));
    let cfg = DeviceConfig::resolve(&e, std::slice::from_ref(&gsd)).unwrap();
    assert!(cfg.find(1, 2).is_none());

    // PROFIsafe needs F-parameters: refused with a clear message.
    e.plug_submodule(1, 2, Some("IDS_SAFE"));
    let err = DeviceConfig::resolve(&e, std::slice::from_ref(&gsd)).unwrap_err().to_string();
    assert!(err.contains("PROFIsafe"), "{err}");

    // Choices survive a project save/load.
    e.plug_submodule(1, 2, None);
    let json = serde_json::to_string(&e).unwrap();
    let back: DeviceEntry = serde_json::from_str(&json).unwrap();
    assert_eq!(back, e);
    assert_eq!(back.submodule_in(1, 3), Some("IDS_TEL1"));
}

#[test]
fn connects_and_exchanges_telegram_data() {
    let gsd = GsdFile::parse(DRIVE_GSDML, "drive.xml").unwrap();
    let mut e = drive_entry(&gsd);
    e.plug_submodule(1, 3, Some("IDS_TEL1"));
    e.reduction_ratio = 4;
    let cfg = DeviceConfig::resolve(&e, std::slice::from_ref(&gsd)).unwrap();

    let hub = MemoryHub::new();
    let sim = SimDevice::spawn(
        hub.port([2, 0, 0, 0, 0x10, 1]),
        hub.udp_socket(SocketAddrV4::new(e.ip, RPC_PORT)),
        SimConfig {
            station_name: "drive-1".into(),
            ip: e.ip,
            netmask: e.netmask,
            vendor_id: gsd.vendor_id,
            device_id: gsd.device_id,
            type_name: "drive".into(),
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
    ctrl.connect(0);
    let dev = ctrl.devices()[0].clone();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) && dev.state() != DeviceState::Running {
        std::thread::sleep(Duration::from_millis(20));
    }
    let log: Vec<String> = ctrl.log_lines(0).into_iter().map(|l| l.text).collect();
    assert_eq!(dev.state(), DeviceState::Running, "{log:#?}");

    // The device was told: telegram 1 in subslot 3, API 0x3A00, 4 bytes each way.
    let sim_log = sim.take_log();
    assert!(sim_log.iter().any(|l| l == "expected 1/3 api 0x3A00 ident 0x00000001 in 4 out 4"), "{sim_log:#?}");
    assert!(sim_log.iter().any(|l| l == "expected 1/1 api 0x3A00 ident 0x0000FFFF in 0 out 0"), "{sim_log:#?}");
    assert!(sim_log.iter().any(|l| l == "expected 0/1 api 0x0000 ident 0x00000001 in 0 out 0"), "{sim_log:#?}");

    // Control word + speed setpoint out; the simulator loops them back as status + speed.
    dev.set_output(1, 3, 0, &[0x04, 0x7F, 0x40, 0x00]).unwrap();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) && dev.input(1, 3).map(|(d, _)| d) != Some(vec![0x04, 0x7F, 0x40, 0x00]) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(dev.input(1, 3).map(|(d, _)| d), Some(vec![0x04, 0x7F, 0x40, 0x00]));
    ctrl.disconnect(0);
}
