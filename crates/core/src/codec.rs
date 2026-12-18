//! Byte writer / reader helpers. Protocol blocks are big endian.

use crate::uuid::Uuid;
use anyhow::{bail, Result};

#[derive(Default)]
pub struct W {
    pub buf: Vec<u8>,
}

impl W {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }
    pub fn zeros(&mut self, n: usize) -> &mut Self {
        self.buf.resize(self.buf.len() + n, 0);
        self
    }
    pub fn uuid(&mut self, u: &Uuid) -> &mut Self {
        self.bytes(&u.0)
    }
    /// Pad with zeros to a multiple of `align` bytes.
    pub fn align(&mut self, align: usize) -> &mut Self {
        while self.buf.len() % align != 0 {
            self.buf.push(0);
        }
        self
    }
    /// Write a block: BlockType, BlockLength, version 1.0, then content.
    pub fn block(&mut self, block_type: u16, f: impl FnOnce(&mut W)) -> &mut Self {
        let start = self.buf.len();
        self.u16(block_type).u16(0).u8(1).u8(0);
        f(self);
        let len = (self.buf.len() - start - 4) as u16;
        self.buf[start + 2..start + 4].copy_from_slice(&len.to_be_bytes());
        self
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

pub struct R<'a> {
    pub b: &'a [u8],
    pub pos: usize,
}

impl<'a> R<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        R { b, pos: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            bail!("truncated data (need {n} bytes at offset {}, have {})", self.pos, self.remaining());
        }
        let s = &self.b[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    pub fn u32(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn u32_le(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    pub fn mac(&mut self) -> Result<[u8; 6]> {
        let mut m = [0u8; 6];
        m.copy_from_slice(self.take(6)?);
        Ok(m)
    }
    pub fn uuid(&mut self) -> Result<Uuid> {
        let mut u = [0u8; 16];
        u.copy_from_slice(self.take(16)?);
        Ok(Uuid(u))
    }
}

/// A block inside an RPC argument buffer.
pub struct Block<'a> {
    pub block_type: u16,
    pub content: &'a [u8],
}

/// Split a buffer into consecutive blocks.
pub fn blocks(buf: &[u8]) -> Result<Vec<Block<'_>>> {
    let mut out = Vec::new();
    let mut r = R::new(buf);
    while r.remaining() >= 6 {
        let block_type = r.u16()?;
        let len = r.u16()? as usize;
        if len < 2 {
            bail!("block 0x{block_type:04X} has invalid length {len}");
        }
        let _ver = r.take(2)?;
        let content = r.take(len - 2)?;
        out.push(Block { block_type, content });
    }
    Ok(out)
}
