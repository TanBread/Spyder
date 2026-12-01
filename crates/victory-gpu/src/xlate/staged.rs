//! Step 1-3 of the scaffolding: THE GATEKEEPER STAGING RING.
//!
//! CPU-side structures that receive closed-chunk bytes via one guarded
//! memcpy ([`crate::safecopy`] — the watch/VEH machinery, fail-soft instead
//! of faulting). The GPU will read ONLY these buffers: they are host-visible
//! upload-heap allocations made through `Host::upload_buffer` (the same
//! provably-resident, CPU-mapped, GPU-readable pattern `host\awake.rs` and
//! the upload paths use — `buffer_resident` + persistent `Map` at creation).
//! Title memory never reaches the GPU from here: a chunk's bytes are copied
//! once, on the CPU, under the guard.
//!
//! The ring: N slots of fixed capacity. `capture` appends a chunk's bytes
//! to the current slot and hands back where it landed (`Slot` + offset +
//! length) — that placement is what a future dispatch binds as the SRV
//! root descriptor (GPU VA = slot VA + offset). When a slot fills, the ring
//! advances; a capture that finds every slot full returns `None` (the
//! dispatcher flushes/quanta first — run-to-completion, never a mid-quantum
//! stall).
//!
//! PERF: one guarded sequential memcpy per closed chunk (sub-ms for a
//! frame's ~435 chunks at chunk sizes of a few KiB); `// PERF` marks below
//! flag the spots a later pass may tune (slot count, capacity).

use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// One host-visible staging buffer the GPU may read.
pub(crate) struct Slot {
    /// The resident buffer (upload heap: CPU-mapped, GPU-readable).
    buffer: ID3D12Resource,
    /// Its persistent mapping (`Host::upload_buffer` maps at creation).
    data: *mut u8,
    cap: usize,
    /// Bytes captured so far.
    len: usize,
}

// SAFETY: the buffer is free-threaded D3D12; the mapping is stable for the
// buffer's life; `len` is only touched under the ring's lock.
unsafe impl Send for Slot {}

impl Slot {
    /// Where this slot's captured bytes begin for the GPU (byte offset).
    /// `len: 0` — the caller stamps the real chunk length (see `capture`).
    fn placement(&self) -> Placed {
        Placed {
            slot: unsafe { self.buffer.GetGPUVirtualAddress() },
            offset: self.len as u64,
            len: 0,
        }
    }
}

/// Where a captured chunk landed: GPU base of its slot + byte offset, length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    /// The slot's GPU virtual address (upload heap, resident).
    pub(crate) slot: u64,
    /// Byte offset of this chunk inside the slot.
    pub(crate) offset: u64,
    /// The chunk's byte length.
    pub(crate) len: u64,
}

impl Placed {
    /// The GPU address the kernel binds for this chunk.
    pub(crate) fn gpu_va(&self) -> u64 {
        self.slot + self.offset
    }
}

/// A ring of host-visible staging slots receiving closed-chunk bytes.
pub(crate) struct Ring {
    slots: Vec<Slot>,
    cur: usize,
    /// Chunks captured / bytes copied (frame-line stats later).
    pub(crate) chunks: u64,
    pub(crate) bytes: u64,
}

impl Ring {
    /// A ring of `slots` buffers of `slot_bytes` each, host-visible and
    /// GPU-readable. `None` without a host device (callers skip, as
    /// `awake.rs` tests do).
    pub(crate) fn new(slots: usize, slot_bytes: usize) -> Option<Ring> {
        let host = crate::host::host()?;
        let mut made = Vec::with_capacity(slots);
        for _ in 0..slots {
            let (buffer, data) = host.upload_buffer(slot_bytes as u64)?;
            made.push(Slot { buffer, data, cap: slot_bytes, len: 0 });
        }
        Some(Ring { slots: made, cur: 0, chunks: 0, bytes: 0 })
    }

    /// THE GATEKEEPER: one guarded sequential memcpy of `bytes` into the
    /// current slot. Where it landed; `None` when the ring is full (every
    /// slot has unflushed captures — the dispatcher must run a quantum
    /// first) or the chunk is larger than a slot.
    pub(crate) fn capture(&mut self, bytes: &[u8]) -> Option<Placed> {
        if bytes.len() > self.slots.first()?.cap {
            // A chunk bigger than one slot is a caller bug at these sizes
            // (CHUNK = 1024 words = 8 KiB; slots are far larger).
            return None;
        }
        let start = self.cur;
        loop {
            let slot = &mut self.slots[self.cur];
            if slot.len + bytes.len() <= slot.cap {
                let at = slot.len;
                // SAFETY: `data` points at `cap` bytes of our own mapping;
                // no Rust reference covers the destination; the source is
                // the caller's chunk bytes (our memory, not title memory).
                // `safecopy::on` installs the VEH that turns a fault into
                // a soft failure instead of a crash.
                let ok = if crate::safecopy::on() {
                    unsafe { crate::safecopy::copy(slot.data.add(at), bytes.as_ptr(), bytes.len()) }
                } else {
                    // SAFETY: as above; plain copy when the guard is off.
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), slot.data.add(at), bytes.len());
                    }
                    true
                };
                if !ok {
                    // A page could not be read/written: the chunk did NOT
                    // land — fall through to advance, and report failure if
                    // every slot refuses (containment: caller diverts).
                    return None;
                }
                slot.len += bytes.len();
                let placed = slot.placement();
                let placed = Placed { len: bytes.len() as u64, ..placed };
                self.chunks += 1;
                self.bytes += bytes.len() as u64;
                return Some(placed);
            }
            // Slot full: advance, wrapping once; a full ring gives up.
            self.cur = (self.cur + 1) % self.slots.len();
            if self.cur == start {
                return None;
            }
        }
    }

    /// Marks the current slot's captured bytes consumed (the GPU has read
    /// them — the dispatcher calls this after the fence for that quantum).
    /// PERF: per-slot release instead of whole-ring reset would let two
    /// quanta overlap capture/read; today one quantum at a time (run-to-
    /// completion) makes the simple version correct.
    pub(crate) fn flush(&mut self) {
        for slot in &mut self.slots {
            slot.len = 0;
        }
        self.cur = 0;
    }

    /// The bytes captured into slot `i` so far (readback/verification).
    #[cfg(test)]
    pub(crate) fn slot_bytes(&self, i: usize) -> &[u8] {
        let slot = &self.slots[i];
        // SAFETY: `data` holds `len` bytes of our mapping; the ring is
        // locked by the caller (tests are single-threaded per ring).
        unsafe { std::slice::from_raw_parts(slot.data, slot.len) }
    }

    /// The number of slots (tests / dispatch planning).
    pub(crate) fn slots(&self) -> usize {
        self.slots.len()
    }

    /// The GPU address of slot `i` (dispatch binds this).
    pub(crate) fn slot_va(&self, i: usize) -> u64 {
        // SAFETY: a plain query on a live resource (same pattern as awake.rs).
        unsafe { self.slots[i].buffer.GetGPUVirtualAddress() }
    }

    /// The capacity of one slot.
    pub(crate) fn slot_cap(&self) -> usize {
        self.slots.first().map_or(0, |s| s.cap)
    }
}

/// Serializes rings handed to more than one thread (capture vs flush).
pub(crate) type Locked = Mutex<Ring>;

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic closed chunk (words shaped like `list\thin.rs` streams:
    /// op | len<<16 followed by args) captured through the gatekeeper lands
    /// byte-identical in the staging slot — the invariant the GPU relies on:
    /// what the kernel reads IS what the CPU captured.
    #[test]
    fn a_captured_chunk_is_byte_identical() {
        let Some(mut ring) = Ring::new(4, 64 * 1024) else {
            return; // no host device in this process; awake tests skip the same way
        };
        // Synthetic chunk: header word + 64 argument words, deterministic.
        let mut chunk = vec![0u64; 65];
        chunk[0] = 7 | (64u64 << 16);
        for (i, w) in chunk[1..].iter_mut().enumerate() {
            *w = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xDEAD_BEEF_CAFE_F00D;
        }
        let bytes: Vec<u8> = chunk.iter().flat_map(|w| w.to_le_bytes()).collect();

        let placed = ring.capture(&bytes).expect("ring has room");
        assert_eq!(placed.len as usize, bytes.len());
        assert_eq!(ring.slot_bytes(0), bytes.as_slice(), "staged bytes must be byte-identical");
        assert_eq!(ring.chunks, 1);
        assert_eq!(ring.bytes as usize, bytes.len());
        // The placement the GPU would bind is inside the slot.
        assert!(placed.offset + placed.len <= ring.slot_cap() as u64);
        assert_eq!(placed.gpu_va(), placed.slot + placed.offset);
    }

    /// The staging buffer is provably resident host-visible memory: the
    /// upload heap allocation exists, has a GPU VA (the kernel binds it),
    /// and is CPU-mapped (the gatekeeper writes it).
    #[test]
    fn the_staging_buffer_is_resident_host_visible_memory() {
        let Some(ring) = Ring::new(2, 4096) else {
            return; // no host device
        };
        assert_eq!(ring.slots(), 2);
        assert_eq!(ring.slot_cap(), 4096);
        for i in 0..ring.slots() {
            assert_ne!(ring.slot_va(i), 0, "slot must have a GPU VA to bind");
        }
        // And it is CPU-writable through the mapping (capture proves it in
        // the test above; here we just require the mapping exists).
        assert!(!ring.slots.first().unwrap().data.is_null());
    }

    /// The ring wraps to the next slot when one fills, and reports full
    /// (None) instead of overwriting — the dispatcher flushes then.
    #[test]
    fn the_ring_wraps_and_never_overwrites() {
        let Some(mut ring) = Ring::new(2, 16) else {
            return;
        };
        let a = vec![1u8; 16];
        let b = vec![2u8; 16];
        let c = vec![3u8; 16];
        assert!(ring.capture(&a).is_some(), "slot 0");
        assert!(ring.capture(&b).is_some(), "wrapped to slot 1");
        assert!(ring.capture(&c).is_none(), "ring full: refuse, never overwrite");
        assert_eq!(ring.slot_bytes(0), a.as_slice());
        assert_eq!(ring.slot_bytes(1), b.as_slice());
        ring.flush();
        // Two captures landed (a, b); the refused c never counted — stats
        // survive the flush, but refusals are never recorded as captures.
        assert_eq!(ring.chunks, 2, "stats survive the flush");
        assert!(ring.capture(&c).is_some(), "room again after flush");
    }

    /// A chunk bigger than a slot is refused up front.
    #[test]
    fn an_oversized_chunk_is_refused() {
        let Some(mut ring) = Ring::new(2, 8) else {
            return;
        };
        assert!(ring.capture(&[0u8; 9]).is_none());
        assert_eq!(ring.chunks, 0);
    }
}
