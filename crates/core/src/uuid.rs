//! Minimal UUID type (stored in big-endian / network order).

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Uuid(pub [u8; 16]);

impl Uuid {
    pub const NIL: Uuid = Uuid([0; 16]);

    pub const fn from_u128(v: u128) -> Self {
        Uuid(v.to_be_bytes())
    }

    pub fn random() -> Self {
        let mut b: [u8; 16] = rand::random();
        b[6] = (b[6] & 0x0F) | 0x40; // version 4
        b[8] = (b[8] & 0x3F) | 0x80; // variant
        Uuid(b)
    }

    /// DCE/RPC little-endian wire form: first three fields byte-swapped.
    pub fn to_le_wire(&self) -> [u8; 16] {
        let mut o = self.0;
        o[0..4].reverse();
        o[4..6].reverse();
        o[6..8].reverse();
        o
    }

    pub fn from_le_wire(b: &[u8]) -> Self {
        let mut o = [0u8; 16];
        o.copy_from_slice(&b[..16]);
        o[0..4].reverse();
        o[4..6].reverse();
        o[6..8].reverse();
        Uuid(o)
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(
            f,
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )
    }
}

impl fmt::Debug for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// RPC interface of an IO device.
pub const DEVICE_INTERFACE: Uuid = Uuid::from_u128(0xDEA00001_6C97_11D1_8271_00A02442DF7D);
/// RPC interface of an IO controller.
pub const CONTROLLER_INTERFACE: Uuid = Uuid::from_u128(0xDEA00002_6C97_11D1_8271_00A02442DF7D);

/// RPC object UUID that addresses a device instance.
pub fn object_uuid(instance: u16, device_id: u16, vendor_id: u16) -> Uuid {
    Uuid::from_u128(
        0xDEA00000_6C97_11D1_8271_0000_0000_0000
            | ((instance as u128) << 32)
            | ((device_id as u128) << 16)
            | vendor_id as u128,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn le_roundtrip() {
        let u = DEVICE_INTERFACE;
        let w = u.to_le_wire();
        assert_eq!(&w[..4], &[0x01, 0x00, 0xA0, 0xDE]);
        assert_eq!(Uuid::from_le_wire(&w), u);
        assert_eq!(object_uuid(1, 0x0203, 0x002A).to_string(), "dea00000-6c97-11d1-8271-00010203002a");
    }
}
