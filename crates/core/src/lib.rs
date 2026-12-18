//! FieldLink core: an IO controller for industrial real-time Ethernet
//! (EtherType 0x8892) devices described by GSDML files.
//!
//! * [`dcp`]: discovery, name / IP assignment
//! * [`rpc`] + [`blocks`]: connection setup, record writes, control
//! * [`controller`]: the engine (cyclic data exchange, alarms)
//! * [`config`]: project model and data layout
//! * [`sim`]: built-in simulated device

pub mod blocks;
pub mod codec;
pub mod config;
pub mod controller;
pub mod dcp;
pub mod frames;
pub mod rpc;
pub mod sim;
pub mod trend;
pub mod uuid;
pub mod value;

pub use config::{DeviceConfig, DeviceEntry, IoLayout, Project, SlotEntry};
pub use controller::{Controller, DeviceRt, DeviceState, Network};
pub use fieldlink_gsd as gsd;
pub use fieldlink_net as net;
