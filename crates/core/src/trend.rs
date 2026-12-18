//! Trend recorder: samples chosen IO values at a fixed period in a background
//! thread and keeps them in ring buffers for charting and CSV export.
//!
//! A sample is NaN while the device is not running or the value is unavailable,
//! so charts show a gap instead of a misleading flat line.

use crate::config::{DeviceConfig, TrendSignal};
use crate::controller::{Controller, DeviceState};
use crate::value;
use fieldlink_gsd::DataItem;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Samples kept per signal (10 ms period: about 33 minutes).
pub const DEFAULT_CAPACITY: usize = 200_000;

/// Where a trended value comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalRef {
    pub device: usize,
    pub slot: u16,
    pub subslot: u16,
    /// Output data (what the controller sends) instead of input data.
    pub output: bool,
    /// Byte offset of the item inside the submodule's data.
    pub offset: usize,
    pub item: DataItem,
    /// One bit of the item instead of its numeric value.
    pub bit: Option<u16>,
}

/// Name of a bit of a data item (from the GSDML, else "bit N").
pub fn bit_name(item: &DataItem, bit: u16) -> String {
    item.bits.iter().find(|b| b.bit_offset == bit).map(|b| b.name.clone()).unwrap_or_else(|| format!("bit {bit}"))
}

impl SignalRef {
    /// Find a saved signal in the online devices (`cfgs[i]` is device `i`).
    pub fn resolve(s: &TrendSignal, cfgs: &[&DeviceConfig]) -> Option<SignalRef> {
        let (device, cfg) = cfgs.iter().enumerate().find(|(_, c)| c.station_name == s.device)?;
        let ss = cfg.slots.iter().filter(|sl| sl.slot == s.slot).flat_map(|sl| &sl.subslots).find(|ss| ss.subslot == s.subslot)?;
        let items = if s.output { &ss.outputs } else { &ss.inputs };
        let mut offset = 0;
        for item in items {
            if item.name == s.item {
                if !value::is_numeric(item) || s.bit.is_some_and(|b| b as usize >= item.length * 8) {
                    return None;
                }
                return Some(SignalRef { device, slot: s.slot, subslot: s.subslot, output: s.output, offset, item: item.clone(), bit: s.bit });
            }
            offset += item.length;
        }
        None
    }

    /// The saved form of this signal.
    pub fn to_saved(&self, station: &str) -> TrendSignal {
        TrendSignal {
            device: station.to_string(),
            slot: self.slot,
            subslot: self.subslot,
            output: self.output,
            item: self.item.name.clone(),
            bit: self.bit,
            hidden: false,
        }
    }

    /// Display name, e.g. "dev-1/1.1 Inputs 0-7.bit 3 (out)".
    pub fn label(&self, station: &str) -> String {
        let bit = self.bit.map(|b| format!(".{}", bit_name(&self.item, b))).unwrap_or_default();
        let dir = if self.output { " (out)" } else { "" };
        format!("{station}/{}.{} {}{bit}{dir}", self.slot, self.subslot, self.item.name)
    }

    fn sample(&self, ctrl: &Controller) -> f64 {
        let Some(dev) = ctrl.devices().get(self.device) else { return f64::NAN };
        if dev.state() != DeviceState::Running {
            return f64::NAN;
        }
        let data = if self.output { dev.output(self.slot, self.subslot) } else { dev.input(self.slot, self.subslot) };
        data.and_then(|(d, _)| value::to_f64(&self.item, d.get(self.offset..self.offset + self.item.length)?, self.bit))
            .unwrap_or(f64::NAN)
    }

    /// Digital signals (bits, booleans) are drawn as steps.
    pub fn is_digital(&self) -> bool {
        self.bit.is_some() || self.item.data_type == fieldlink_gsd::DataType::Bool
    }
}

pub struct Series {
    pub label: String,
    pub sig: SignalRef,
    /// (seconds since the recorder was created, value)
    pub points: VecDeque<(f64, f64)>,
}

impl Series {
    /// Last sample at or before `t` (for cursors).
    pub fn value_at(&self, t: f64) -> Option<f64> {
        let i = self.points.partition_point(|p| p.0 <= t);
        (i > 0).then(|| self.points[i - 1].1).filter(|v| !v.is_nan())
    }

    /// Points between `t0` and `t1` reduced to at most about `2 * buckets`
    /// points (min and max per bucket, in time order). NaN gaps are kept.
    pub fn decimated(&self, t0: f64, t1: f64, buckets: usize) -> Vec<(f64, f64)> {
        let start = self.points.partition_point(|p| p.0 < t0).saturating_sub(1);
        let end = (self.points.partition_point(|p| p.0 <= t1) + 1).min(self.points.len());
        let n = end.saturating_sub(start);
        if n <= buckets.max(1) * 2 {
            return self.points.range(start..end).copied().collect();
        }
        let width = (t1 - t0) / buckets as f64;
        let mut out = Vec::with_capacity(buckets * 2 + 2);
        let mut i = start;
        while i < end {
            let b = ((self.points[i].0 - t0) / width).floor();
            let (mut lo, mut hi): (Option<(f64, f64)>, Option<(f64, f64)>) = (None, None);
            let mut gap = false;
            while i < end && ((self.points[i].0 - t0) / width).floor() == b {
                let p = self.points[i];
                if p.1.is_nan() {
                    gap = true;
                } else {
                    if lo.is_none_or(|l| p.1 < l.1) {
                        lo = Some(p);
                    }
                    if hi.is_none_or(|h| p.1 > h.1) {
                        hi = Some(p);
                    }
                }
                i += 1;
            }
            match (lo, hi) {
                (Some(l), Some(h)) if l.0 <= h.0 => out.extend([l, h]),
                (Some(l), Some(h)) => out.extend([h, l]),
                _ => {}
            }
            if gap {
                out.push((self.points[i - 1].0, f64::NAN));
            }
        }
        out
    }
}

struct State {
    series: Vec<Series>,
    period: Duration,
    paused: bool,
    capacity: usize,
}

/// The recorder. Create once; [`Trend::attach`] starts sampling a controller.
pub struct Trend {
    state: Arc<Mutex<State>>,
    t0: Instant,
    worker: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl Default for Trend {
    fn default() -> Self {
        Self::new()
    }
}

impl Trend {
    pub fn new() -> Self {
        Trend {
            state: Arc::new(Mutex::new(State {
                series: vec![],
                period: Duration::from_millis(50),
                paused: false,
                capacity: DEFAULT_CAPACITY,
            })),
            t0: Instant::now(),
            worker: None,
        }
    }

    /// Seconds since the recorder was created (the time axis).
    pub fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// Start sampling `ctrl` (stops any previous sampler).
    pub fn attach(&mut self, ctrl: Controller) {
        self.detach();
        let stop = Arc::new(AtomicBool::new(false));
        let (st, s, t0) = (self.state.clone(), stop.clone(), self.t0);
        let h = std::thread::Builder::new()
            .name("trend".into())
            .spawn(move || {
                let mut next = Instant::now();
                while !s.load(Ordering::Relaxed) {
                    let period = {
                        let mut g = st.lock();
                        if !g.paused {
                            let t = t0.elapsed().as_secs_f64();
                            let cap = g.capacity;
                            for se in g.series.iter_mut() {
                                let v = se.sig.sample(&ctrl);
                                if se.points.len() >= cap {
                                    se.points.pop_front();
                                }
                                se.points.push_back((t, v));
                            }
                        }
                        g.period
                    };
                    next += period;
                    let now = Instant::now();
                    if next < now {
                        next = now; // fell behind: don't burst
                    }
                    std::thread::sleep(next - now);
                }
            })
            .expect("spawn trend thread");
        self.worker = Some((stop, h));
    }

    /// Stop sampling; recorded data is kept.
    pub fn detach(&mut self) {
        if let Some((stop, h)) = self.worker.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = h.join();
        }
    }

    pub fn is_attached(&self) -> bool {
        self.worker.is_some()
    }

    /// Add a signal; returns false if it is already trended.
    pub fn add(&self, label: String, sig: SignalRef) -> bool {
        let mut g = self.state.lock();
        if g.series.iter().any(|s| s.sig == sig) {
            return false;
        }
        g.series.push(Series { label, sig, points: VecDeque::new() });
        true
    }

    pub fn remove(&self, sig: &SignalRef) {
        self.state.lock().series.retain(|s| &s.sig != sig);
    }

    pub fn contains(&self, sig: &SignalRef) -> bool {
        self.state.lock().series.iter().any(|s| &s.sig == sig)
    }

    /// Keep only the signals for which `f` returns true.
    pub fn retain(&self, mut f: impl FnMut(&SignalRef) -> bool) {
        self.state.lock().series.retain(|s| f(&s.sig));
    }

    /// Remove all signals.
    pub fn remove_all(&self) {
        self.state.lock().series.clear();
    }

    /// Delete recorded samples, keep the signals.
    pub fn clear_data(&self) {
        for s in self.state.lock().series.iter_mut() {
            s.points.clear();
        }
    }

    pub fn period(&self) -> Duration {
        self.state.lock().period
    }

    pub fn set_period(&self, p: Duration) {
        self.state.lock().period = p.max(Duration::from_millis(1));
    }

    pub fn paused(&self) -> bool {
        self.state.lock().paused
    }

    pub fn set_paused(&self, p: bool) {
        self.state.lock().paused = p;
    }

    /// Run `f` with the series (locked; keep it short).
    pub fn with_series<R>(&self, f: impl FnOnce(&[Series]) -> R) -> R {
        f(&self.state.lock().series)
    }

    /// Time span of the recorded data.
    pub fn span(&self) -> Option<(f64, f64)> {
        self.with_series(|ss| {
            let lo = ss.iter().filter_map(|s| s.points.front().map(|p| p.0)).reduce(f64::min)?;
            let hi = ss.iter().filter_map(|s| s.points.back().map(|p| p.0)).reduce(f64::max)?;
            Some((lo, hi))
        })
    }

    /// All recorded samples as CSV (one row per sample time, empty cells for gaps).
    pub fn to_csv(&self) -> String {
        self.with_series(|ss| {
            let mut out = String::from("time_s");
            for s in ss {
                out.push(',');
                out.push_str(&value::csv_field(&s.label));
            }
            out.push('\n');
            // All series are sampled together, but may have been added at different times.
            let mut idx: Vec<usize> = vec![0; ss.len()];
            loop {
                let Some(t) = ss.iter().zip(&idx).filter_map(|(s, &i)| s.points.get(i).map(|p| p.0)).reduce(f64::min) else {
                    break;
                };
                let _ = write!(out, "{t:.4}");
                for (s, i) in ss.iter().zip(idx.iter_mut()) {
                    out.push(',');
                    if let Some(p) = s.points.get(*i).filter(|p| p.0 == t) {
                        if !p.1.is_nan() {
                            let _ = write!(out, "{}", p.1);
                        }
                        *i += 1;
                    }
                }
                out.push('\n');
            }
            out
        })
    }
}

impl Drop for Trend {
    fn drop(&mut self) {
        self.detach();
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use fieldlink_gsd::DataType;

    fn sig(bit: Option<u16>) -> SignalRef {
        SignalRef {
            device: 0,
            slot: 1,
            subslot: 1,
            output: false,
            offset: 0,
            item: DataItem {
                name: "x".into(),
                gsd_type: "Unsigned16".into(),
                data_type: DataType::U16,
                length: 2,
                use_as_bits: false,
                bits: vec![],
            },
            bit,
        }
    }

    #[test]
    fn to_f64_bits() {
        let s = sig(Some(9));
        assert_eq!(value::to_f64(&s.item, &[0x02, 0x00], s.bit), Some(1.0));
        assert_eq!(value::to_f64(&s.item, &[0x00, 0x02], s.bit), Some(0.0));
        assert_eq!(value::to_f64(&s.item, &[0x12, 0x34], None), Some(4660.0));
    }

    #[test]
    fn decimation_and_csv() {
        let t = Trend::new();
        t.add("a, b".into(), sig(None));
        t.add("bit".into(), sig(Some(0)));
        assert!(!t.add("dup".into(), sig(None)));
        {
            let mut g = t.state.lock();
            for i in 0..1000 {
                let v = if i == 500 { f64::NAN } else { (i % 10) as f64 };
                g.series[0].points.push_back((i as f64 * 0.01, v));
            }
            g.series[1].points.push_back((900.0 * 0.01, 1.0));
        }
        let d = t.with_series(|s| s[0].decimated(0.0, 10.0, 50));
        assert!(d.len() <= 50 * 2 + 3, "{}", d.len());
        assert!(d.iter().any(|p| p.1.is_nan()), "gap kept");
        assert_eq!(d.iter().filter(|p| !p.1.is_nan()).map(|p| p.1).fold(f64::MIN, f64::max), 9.0);
        assert_eq!(t.with_series(|s| s[0].value_at(1.234)), Some(3.0));
        assert_eq!(t.span(), Some((0.0, 999.0 * 0.01)));
        let csv = t.to_csv();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], "time_s,\"a, b\",bit");
        assert_eq!(lines[1], "0.0000,0,");
        assert_eq!(lines[501], "5.0000,,");
        assert!(lines.contains(&"9.0000,0,1"));
        assert_eq!(lines.len(), 1001);
    }
}
