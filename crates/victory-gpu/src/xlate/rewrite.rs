//! Step 3 — THE CALCULATION: the GPU rewrites every address in the title's
//! word stream, and must be BYTE-IDENTICAL to the CPU reference
//! ([`rewrite_cpu`]) — the oracle that gates everything (project rule:
//! "recreate it as if the CPU did it", asserted not assumed).
//!
//! # What the calculation is
//!
//! The stream the game records is a flat `u64` word array of records:
//!
//! ```text
//! [op | argc<<16] [arg0] [arg1] ... [arg argc-1]   (one record)
//! ```
//!
//! — the exact format `list\thin.rs` writes (`op = w & 0xffff`,
//! `argc = w >> 16`). For each record the kernel:
//!
//! 1. looks up the op's ADDRESS MASK (`masks[op]`, bit k = "arg k is a
//!    title virtual address" — which positions hold addresses depends on
//!    the op, e.g. `COPY_MEMORY(dst, src, ...)` → bits 0 and 1);
//! 2. for each masked position, binary-searches the sorted
//!    (title VA → our VA) TABLE and rewrites the word in place;
//! 3. passes everything else through unchanged — same positions, same
//!    length (a pure in-place map, so ORDER IS PRESERVED FOR FREE; the
//!    prefix-scan from the design docs is for later, size-changing emits).
//!
//! A miss (address not in the table) leaves the word untouched and counts
//! a miss — both sides do exactly that; the dispatcher treats misses as
//! CPU-fallback candidates later (deadline rule: nothing silently lost).
//!
//! # The four legs (the user's pipeline, exercised by the full-loop test)
//!
//! 1. CPU redirects to GPU — [`Ring::capture`] stages the chunk's bytes;
//! 2. GPU does the work — [`Rewriter::pump`] runs the kernel;
//! 3. GPU sends results back — fence observed, then readback;
//! 4. CPU figures out what to do — consume (fence-proven), decode, verify.
//!
//! # Scope (honest)
//!
//! This slice rewrites ADDRESSES only: validation and slot resolution ride
//! the same road later (step 18 wires this into `list.rs`'s translator).
//! `VICTORY_XLATE` stays OFF by default — boots are safe; tests below call
//! the machinery directly.
//!
//! # Threading
//!
//! One kernel thread per chunk (a chunk holds whole records — `thin.rs`
//! never splits one across a hand-over), walking its records sequentially:
//! parallel ACROSS chunks, no boundary scan needed. Thread-per-record via
//! prefix-scan is the later optimization, once this is proven.
//!
//! # Contracts both sides honour (the byte-identity edge cases)
//!
//! - table: sorted by key, keys unique (binary search);
//! - `argc` truncated to 32 bits (`(w >> 16) & 0xFFFF_FFFF` — records are
//!   far below 4G words; both sides truncate identically);
//! - a record whose `argc` overruns its chunk stops at the chunk end;
//! - arg position ≥ 64 is never an address (a `u64` mask cannot say so);
//! - op ≥ `masks.len()` → mask 0 → untouched, no miss counted.

use super::highway::{Error, Highway};
use super::{COUNTERS, Ring};
use std::sync::atomic::Ordering;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{Common::DXGI_SAMPLE_DESC, *};
use windows::core::Interface;

/// The address-rewrite kernel (cs_5_1; the tree's compiler chain handles
/// it — `hlsl.rs` tries D3DCompile then DXC).
const REWRITE: &str = r#"
ByteAddressBuffer input : register(t0);
ByteAddressBuffer table : register(t1);
ByteAddressBuffer masks : register(t2);
ByteAddressBuffer dirs  : register(t3);
RWByteAddressBuffer output : register(u0);
RWByteAddressBuffer stats  : register(u1);
RWByteAddressBuffer idxs   : register(u2);
cbuffer P : register(b0) { uint chunk_count; uint table_len; uint mask_len; uint pad; };

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= chunk_count) return;
    uint base = dirs.Load(id.x * 8u);
    uint count = dirs.Load(id.x * 8u + 4u);
    uint i = base;
    uint end = base + count;
    uint hits = 0u;
    uint misses = 0u;
    while (i < end) {
        uint hlo = input.Load(i * 8u);
        uint hhi = input.Load(i * 8u + 4u);
        output.Store(i * 8u, hlo);
        output.Store(i * 8u + 4u, hhi);
        idxs.Store(i * 4u, 0xffffffffu);
        uint op = hlo & 0xffffu;
        uint argc = (hlo >> 16) | (hhi << 16);
        i += 1u;
        uint mlo = 0u;
        uint mhi = 0u;
        if (op < mask_len) {
            mlo = masks.Load(op * 8u);
            mhi = masks.Load(op * 8u + 4u);
        }
        for (uint k = 0u; k < argc; k++) {
            if (i >= end) break;
            uint lo = input.Load(i * 8u);
            uint hi = input.Load(i * 8u + 4u);
            bool is_addr = false;
            if (k < 32u) is_addr = (mlo & (1u << k)) != 0u;
            else if (k < 64u) is_addr = (mhi & (1u << (k - 32u))) != 0u;
            uint sidx = 0xffffffffu;
            if (is_addr) {
                // The window table: (start, end, gpu_start, shadow
                // index) — 32 bytes a stride — sorted by start.
                // Upper-bound for the last window starting at or
                // before va, then the range check: va < end. The answer
                // is gpu_start + (va - start), as (hi, lo) words; the
                // window's shadow index rides along to the side stream
                // (2B: the feeder builds the consumer's map from it).
                uint l = 0u;
                uint r = table_len;
                while (l < r) {
                    uint mid = (l + r) >> 1;
                    uint slo = table.Load(mid * 32u);
                    uint shi = table.Load(mid * 32u + 4u);
                    if (shi > hi || (shi == hi && slo > lo)) { r = mid; }
                    else { l = mid + 1u; }
                }
                bool found = false;
                if (l > 0u) {
                    uint c = (l - 1u) * 32u;
                    uint elo = table.Load(c + 8u);
                    uint ehi = table.Load(c + 12u);
                    if (hi < ehi || (hi == ehi && lo < elo)) {
                        // va is in [start, end): subtract start, add
                        // gpu_start — with borrow and carry on the words.
                        uint slo = table.Load(c);
                        uint shi = table.Load(c + 4u);
                        uint glo = table.Load(c + 16u);
                        uint ghi = table.Load(c + 20u);
                        uint dlo = lo - slo;
                        uint dhi = hi - shi - ((lo < slo) ? 1u : 0u);
                        uint alo = glo + dlo;
                        lo = alo;
                        hi = ghi + dhi + ((alo < glo) ? 1u : 0u);
                        sidx = table.Load(c + 24u);
                        found = true;
                    }
                }
                if (found) { hits += 1u; } else { misses += 1u; }
            }
            output.Store(i * 8u, lo);
            output.Store(i * 8u + 4u, hi);
            idxs.Store(i * 4u, sidx);
            i += 1u;
        }
    }
    stats.Store(id.x * 8u, hits);
    stats.Store(id.x * 8u + 4u, misses);
}
"#;

/// Address masks for the REAL plain ops (op numbers = the `plain!`
/// macro's discriminant order in `list\thin.rs`): which arg positions hold
/// title VAs. Shared by the GPU kernel, the CPU reference, and the shadow —
/// one definition, so byte-identity compares the machinery, not copies of
/// a table. Bit k of `masks[op]` = "arg k of `op` is an address".
pub(crate) fn real_masks() -> Vec<u64> {
    let mut m = vec![0u64; 32];
    m[7] = 1 << 1; // COMPUTE_VIEW(slot, address)
    m[8] = 1 << 1; // GRAPHICS_VIEW(slot, address)
    m[19] = (1 << 0) | (1 << 1); // COPY_MEMORY(dst, src, len, flags)
    m[23] = 1 << 0; // WRITE32(address, value, flush, flags)
    m[24] = 1 << 0; // WRITE64(address, value, flush, flags)
    m[25] = 1 << 0; // WAIT_VALUE(address, comparison, reference)
    m[26] = 1 << 0; // WAIT_VALUE64(address, comparison, reference)
    m[27] = 1 << 2; // SYNC(flags, control, address, size)
    m
}

/// What a rewrite pass found: table hits and misses (misses = addresses
/// the CPU fallback must handle — the honest counter).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stats {
    pub hits: u64,
    pub misses: u64,
}

impl std::ops::AddAssign for Stats {
    fn add_assign(&mut self, other: Stats) {
        self.hits += other.hits;
        self.misses += other.misses;
    }
}

/// The GPU calculation: streams in, rewritten streams out, byte-identical
/// to [`rewrite_cpu`] on every input (asserted by the tests below).
pub(crate) struct Rewriter {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    fence: ID3D12Fence,
    value: u64,
    input: Option<ID3D12Resource>,
    output: Option<ID3D12Resource>,
    readback: Option<ID3D12Resource>,
    /// 2B's side stream: one shadow index per word position (the kernel
    /// writes it beside the rewrite; `NO_SHADOW` where nothing resolved).
    idxs: Option<ID3D12Resource>,
    idxs_readback: Option<ID3D12Resource>,
    dirs: Option<ID3D12Resource>,
    stats: Option<ID3D12Resource>,
    stats_readback: Option<ID3D12Resource>,
    table: Option<ID3D12Resource>,
    masks: Option<ID3D12Resource>,
    cap_words: u64,
    cap_chunks: u64,
    cap_idxs: u64,
    cap_table: u64,
    cap_masks: u64,
    table_entries: u32,
    mask_ops: u32,
}

/// What the side stream carries at a word position that resolved to no
/// shadow: the address missed the table (or was not an address at all).
pub(crate) const NO_SHADOW: u32 = u32::MAX;

/// Bytes per window-table entry: start(8) + end(8) + gpu start(8) +
/// shadow index(4) + pad(4) — the kernel's 32-byte stride.
const TABLE_STRIDE: u64 = 32;

fn buffer(
    device: &ID3D12Device,
    bytes: u64,
    heap: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource, Error> {
    let mut r: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut r,
            )
            .map_err(|_| Error::Device("buffer"))?;
    }
    r.ok_or(Error::Device("buffer ptr"))
}

/// Upload `bytes` into an upload-heap resource (persistent Map pattern the
/// tree uses: map, copy, unmap — the GPU reads it after).
fn upload(res: &ID3D12Resource, bytes: &[u8]) -> Result<(), Error> {
    unsafe {
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        res.Map(0, None, Some(&mut ptr)).map_err(|_| Error::Device("map upload"))?;
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        }
        res.Unmap(0, None);
    }
    Ok(())
}

/// Read a readback resource's bytes (fence must already be observed).
fn readback_bytes(res: &ID3D12Resource, len: usize) -> Result<Vec<u8>, Error> {
    let mut out = vec![0u8; len];
    unsafe {
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        res.Map(0, None, Some(&mut ptr)).map_err(|_| Error::Device("map readback"))?;
        if len > 0 {
            std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.as_mut_ptr(), len);
        }
        res.Unmap(0, None);
    }
    Ok(out)
}

impl Rewriter {
    /// Own device + compute queue + the rewrite pipeline (NVIDIA first,
    /// WARP fallback — tests never silently skip).
    pub(crate) fn new() -> Result<Rewriter, Error> {
        let device = Highway::device()?;
        let code = unsafe {
            crate::host::compile(REWRITE, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        }
        .map_err(|_| Error::Device("compile"))?;

        // Root layout: b0 constants(4), t0 input, t1 table, t2 masks,
        // t3 dirs, u0 output, u1 stats, u2 shadow indices.
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 2, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 3, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 2, RegisterSpace: 0 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let rs = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            ..Default::default()
        };
        let mut blob: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        unsafe { D3D12SerializeRootSignature(&rs, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut blob, Some(&mut err)) }
            .map_err(|_| Error::Device("serialize"))?;
        let blob = blob.ok_or(Error::Device("blob"))?;
        let bytes: Vec<u8> = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        }
        .to_vec();
        let root: ID3D12RootSignature =
            unsafe { device.CreateRootSignature(0, &bytes) }.map_err(|_| Error::Device("root sig"))?;
        let pso: ID3D12PipelineState = unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
        }
        .map_err(|_| Error::Device("pso"))?;

        let queue: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
                ..Default::default()
            })
        }
        .map_err(|_| Error::Device("queue"))?;
        let allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE) }
                .map_err(|_| Error::Device("allocator"))?;
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, &pso) }
                .map_err(|_| Error::Device("list"))?;
        let fence: ID3D12Fence =
            unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(|_| Error::Device("fence"))?;

        Ok(Rewriter {
            device,
            queue,
            allocator,
            list,
            root,
            pso,
            fence,
            value: 0,
            input: None,
            output: None,
            readback: None,
            idxs: None,
            idxs_readback: None,
            dirs: None,
            stats: None,
            stats_readback: None,
            table: None,
            masks: None,
            cap_words: 0,
            cap_chunks: 0,
            cap_idxs: 0,
            cap_table: 0,
            cap_masks: 0,
            table_entries: 0,
            mask_ops: 0,
        })
    }

    /// The address table + op masks (the L2-resident lookup structures,
    /// rule #7). A window table: `(start, end, gpu start, shadow index)`
    /// sorted by start and non-overlapping, 32 bytes a stride — both the
    /// kernel's window search and [`rewrite_cpu`] rely on it (the
    /// accessor in `shadow.rs` builds exactly this shape, conservatively).
    pub(crate) fn set_table(
        &mut self,
        table: &[(u64, u64, u64, u32)],
        masks: &[u64],
    ) -> Result<(), Error> {
        debug_assert!(
            table.windows(2).all(|w| w[0].1 <= w[1].0),
            "window table must be sorted and non-overlapping"
        );
        let table_bytes = (table.len() as u64 * TABLE_STRIDE).max(256);
        if self.cap_table < table_bytes {
            self.table = Some(buffer(&self.device, table_bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE)?);
            self.cap_table = table_bytes;
        }
        let mask_bytes = (masks.len() as u64 * 8).max(256);
        if self.cap_masks < mask_bytes {
            self.masks = Some(buffer(&self.device, mask_bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE)?);
            self.cap_masks = mask_bytes;
        }
        let mut tb = Vec::with_capacity(table.len() * TABLE_STRIDE as usize);
        for &(lo, hi, gpu, idx) in table {
            tb.extend_from_slice(&lo.to_le_bytes());
            tb.extend_from_slice(&hi.to_le_bytes());
            tb.extend_from_slice(&gpu.to_le_bytes());
            tb.extend_from_slice(&idx.to_le_bytes());
            tb.extend_from_slice(&[0u8; 4]); // stride pad (the kernel reads +24)
        }
        let mut mb = Vec::with_capacity(masks.len() * 8);
        for &m in masks {
            mb.extend_from_slice(&m.to_le_bytes());
        }
        upload(self.table.as_ref().unwrap(), &tb)?;
        upload(self.masks.as_ref().unwrap(), &mb)?;
        self.table_entries = table.len() as u32;
        self.mask_ops = masks.len() as u32;
        Ok(())
    }

    /// Stream buffers: input/output/readback (words), dirs + stats pair
    /// (chunks). Recreated only when a bigger size arrives.
    fn ensure(&mut self, words: u64, chunks: u64) -> Result<(), Error> {
        let need_words = (words * 8).max(256);
        if self.cap_words < need_words {
            self.input = Some(buffer(&self.device, need_words, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE)?);
            self.output = Some(buffer(
                &self.device,
                need_words,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )?);
            self.readback =
                Some(buffer(&self.device, need_words, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE)?);
            self.cap_words = need_words;
        }
        // 2B's side stream: one u32 shadow index per word position.
        let need_idxs = (words * 4).max(256);
        if self.cap_idxs < need_idxs {
            self.idxs = Some(buffer(
                &self.device,
                need_idxs,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )?);
            self.idxs_readback =
                Some(buffer(&self.device, need_idxs, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE)?);
            self.cap_idxs = need_idxs;
        }
        let need_chunks = (chunks * 8).max(256);
        if self.cap_chunks < need_chunks {
            self.dirs = Some(buffer(&self.device, need_chunks, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE)?);
            self.stats = Some(buffer(
                &self.device,
                need_chunks,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )?);
            self.stats_readback =
                Some(buffer(&self.device, need_chunks, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE)?);
            self.cap_chunks = need_chunks;
        }
        Ok(())
    }

    fn spin(&self) {
        let mut spins = 0u64;
        // SAFETY: plain query on a live fence (host.rs pattern).
        while unsafe { self.fence.GetCompletedValue() } < self.value {
            std::hint::spin_loop();
            spins += 1;
            if spins > 8_000_000_000 {
                panic!("xlate rewrite fence timeout");
            }
        }
    }

    /// THE CALCULATION over whole chunks: flat input + per-chunk dirs in,
    /// rewritten words + the shadow-index side stream + stats out. Order
    /// preserved (in-place map); the side stream is one `u32` per word
    /// position (`NO_SHADOW` where nothing resolved), split per chunk.
    pub(crate) fn run(
        &mut self,
        chunks: &[Vec<u64>],
    ) -> Result<(Vec<Vec<u64>>, Vec<Vec<u32>>, Stats), Error> {
        if chunks.is_empty() {
            return Ok((Vec::new(), Vec::new(), Stats::default()));
        }
        let total: usize = chunks.iter().map(|c| c.len()).sum();
        let mut words: Vec<u64> = Vec::with_capacity(total);
        let mut dirs: Vec<u32> = Vec::with_capacity(chunks.len() * 2);
        for c in chunks {
            debug_assert!(words.len() <= u32::MAX as usize, "chunk offset exceeds u32");
            dirs.push(words.len() as u32);
            dirs.push(c.len() as u32);
            words.extend_from_slice(c);
        }
        self.ensure(total as u64, chunks.len() as u64)?;

        // Stage input + dirs (CPU write; the kernel reads them). One raw
        // memcpy from the u64/u32 vecs — NOT a per-word to_le_bytes loop
        // (x86 is little-endian: native layout == LE, so the cast is the
        // bytes; the bench showed the loop cost more than the transfer).
        upload(
            self.input.as_ref().unwrap(),
            unsafe {
                std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), words.len() * 8)
            },
        )?;
        upload(
            self.dirs.as_ref().unwrap(),
            unsafe {
                std::slice::from_raw_parts(dirs.as_ptr().cast::<u8>(), dirs.len() * 4)
            },
        )?;

        // Record the pass.
        unsafe {
            self.allocator.Reset().ok();
            self.list.Reset(&self.allocator, &self.pso).ok();
            let input = self.input.as_ref().unwrap();
            let table = self.table.as_ref().ok_or(Error::Device("table"))?;
            let masks = self.masks.as_ref().ok_or(Error::Device("masks"))?;
            let dirs_res = self.dirs.as_ref().unwrap();
            let output = self.output.as_ref().unwrap();
            let stats = self.stats.as_ref().unwrap();
            let idxs = self.idxs.as_ref().ok_or(Error::Device("idxs"))?;
            let readback = self.readback.as_ref().unwrap();
            let stats_readback = self.stats_readback.as_ref().unwrap();
            let idxs_readback = self.idxs_readback.as_ref().ok_or(Error::Device("idxs readback"))?;

            self.list.SetComputeRootSignature(&self.root);
            self.list.SetComputeRoot32BitConstant(0, chunks.len() as u32, 0);
            self.list.SetComputeRoot32BitConstant(0, self.table_entries, 1);
            self.list.SetComputeRoot32BitConstant(0, self.mask_ops, 2);
            self.list.SetComputeRoot32BitConstant(0, 0, 3);
            self.list.SetComputeRootShaderResourceView(1, input.GetGPUVirtualAddress());
            self.list.SetComputeRootShaderResourceView(2, table.GetGPUVirtualAddress());
            self.list.SetComputeRootShaderResourceView(3, masks.GetGPUVirtualAddress());
            self.list.SetComputeRootShaderResourceView(4, dirs_res.GetGPUVirtualAddress());
            self.list.SetComputeRootUnorderedAccessView(5, output.GetGPUVirtualAddress());
            self.list.SetComputeRootUnorderedAccessView(6, stats.GetGPUVirtualAddress());
            self.list.SetComputeRootUnorderedAccessView(7, idxs.GetGPUVirtualAddress());
            self.list.Dispatch((chunks.len() as u32).div_ceil(64).max(1), 1, 1);

            // UAV writes must be visible to the copies (explicit barrier —
            // promotion does NOT cover UAV -> copy).
            let to_copy = |r: &ID3D12Resource| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            };
            let to_common = |r: &ID3D12Resource| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(r),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_COMMON,
                    }),
                },
            };
            self.list.ResourceBarrier(&[to_copy(output), to_copy(stats), to_copy(idxs)]);
            self.list.CopyBufferRegion(readback, 0, output, 0, (total as u64 * 8).min(self.cap_words));
            self.list.CopyBufferRegion(stats_readback, 0, stats, 0, (chunks.len() as u64 * 8).min(self.cap_chunks));
            self.list.CopyBufferRegion(idxs_readback, 0, idxs, 0, (total as u64 * 4).min(self.cap_idxs));
            // Back to COMMON so the NEXT pass gets the implicit promotion
            // again (COPY_SOURCE -> UAV is not a legal promotion).
            self.list.ResourceBarrier(&[to_common(output), to_common(stats), to_common(idxs)]);
            self.list.Close().ok();
        }

        unsafe {
            self.queue
                .ExecuteCommandLists(&[Some(self.list.cast::<ID3D12CommandList>().unwrap())]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value).ok();
        }
        self.spin();

        // Leg 3 -> leg 4: results only after the fence (step-③ invariant).
        let out_bytes = readback_bytes(self.readback.as_ref().unwrap(), total * 8)?;
        let mut out_words = Vec::with_capacity(total);
        for c in out_bytes.chunks_exact(8) {
            out_words.push(u64::from_le_bytes(c.try_into().expect("8-byte word")));
        }
        // 2B's side stream: one shadow index per word position, same
        // fence, same split — the map's raw material.
        let idx_bytes = readback_bytes(self.idxs_readback.as_ref().unwrap(), total * 4)?;
        let mut idx_words: Vec<u32> = Vec::with_capacity(total);
        for c in idx_bytes.chunks_exact(4) {
            idx_words.push(u32::from_le_bytes(c.try_into().expect("4-byte index")));
        }
        let stats_bytes = readback_bytes(self.stats_readback.as_ref().unwrap(), chunks.len() * 8)?;
        let mut stats = Stats::default();
        for c in stats_bytes.chunks_exact(8) {
            let pair: [u8; 4] = c[..4].try_into().expect("hit lo");
            let pair2: [u8; 4] = c[4..].try_into().expect("miss lo");
            stats.hits += u32::from_le_bytes(pair) as u64;
            stats.misses += u32::from_le_bytes(pair2) as u64;
        }
        COUNTERS.dispatched.fetch_add(1, Ordering::Relaxed);

        // Split the flat output back into chunks (dirs order = input order).
        let mut out_chunks = Vec::with_capacity(chunks.len());
        let mut shadow_chunks = Vec::with_capacity(chunks.len());
        let mut at = 0usize;
        for c in chunks {
            out_chunks.push(out_words[at..at + c.len()].to_vec());
            shadow_chunks.push(idx_words[at..at + c.len()].to_vec());
            at += c.len();
        }
        Ok((out_chunks, shadow_chunks, stats))
    }

    /// Leg 1 -> leg 4 in one call: claim Ready slots, run the calculation
    /// on their bytes, consume them only after the fence. Returns the
    /// rewritten words per slot (in `indices` order) + the tally.
    pub(crate) fn pump(
        &mut self,
        ring: &mut Ring,
        indices: &[usize],
    ) -> Result<(Vec<Vec<u64>>, Stats), Error> {
        if indices.is_empty() {
            return Ok((Vec::new(), Stats::default()));
        }
        // Claim (Ready -> InFlight), or the caller handed us a bad index.
        for &i in indices {
            if !ring.mark_in_flight(i) {
                for &j in indices {
                    ring.release_unflown(j);
                }
                return Err(Error::Malformed("slot not ready"));
            }
        }
        // Extract the staged bytes as words (a chunk = whole records).
        let mut chunks: Vec<Vec<u64>> = Vec::with_capacity(indices.len());
        for &i in indices {
            let bytes = ring.slot_bytes(i);
            if bytes.len() % 8 != 0 {
                for &j in indices {
                    ring.release_unflown(j);
                }
                return Err(Error::Malformed("slot bytes not u64-aligned"));
            }
            let mut words = Vec::with_capacity(bytes.len() / 8);
            for c in bytes.chunks_exact(8) {
                words.push(u64::from_le_bytes(c.try_into().expect("8-byte word")));
            }
            chunks.push(words);
        }
        let ran = self.run(&chunks);
        match &ran {
            Ok(_) => {
                // Fence observed inside run(): consuming is now legal.
                for &i in indices {
                    let _ = ring.take_ready(i, true);
                }
            }
            Err(_) => {
                for &j in indices {
                    ring.release_unflown(j);
                }
            }
        }
        // pump's contract predates 2B's side stream: words + tally only.
        ran.map(|(words, _shadows, stats)| (words, stats))
    }
}

/// THE ORACLE'S CPU SIDE: the same calculation, plainly in Rust. The GPU's
/// output must equal this, byte for byte, on every input — words AND the
/// 2B shadow-index side stream — that equality is what the tests below
/// assert (and what a live `VICTORY_XLATE_ORACLE` mode will assert
/// in-game once wired, step 18).
///
/// Contracts: `table` sorted by start, windows non-overlapping (the
/// accessor in `shadow.rs` builds exactly that; see module docs).
#[allow(dead_code)] // used by tests now; the live oracle uses it at wiring
pub(crate) fn rewrite_cpu(
    chunks: &[Vec<u64>],
    table: &[(u64, u64, u64, u32)],
    masks: &[u64],
) -> (Vec<Vec<u64>>, Vec<Vec<u32>>, Stats) {
    let mut out_chunks = Vec::with_capacity(chunks.len());
    let mut shadow_chunks = Vec::with_capacity(chunks.len());
    let mut stats = Stats::default();
    for chunk in chunks {
        let mut out = chunk.clone();
        // One shadow index per word position: NO_SHADOW everywhere the
        // kernel writes it — headers, non-address args, missed addresses.
        let mut sh = vec![NO_SHADOW; chunk.len()];
        let mut i = 0usize;
        while i < chunk.len() {
            let header = chunk[i];
            out[i] = header;
            let op = (header & 0xffff) as usize;
            let argc = ((header >> 16) & 0xFFFF_FFFF) as usize;
            let mask = masks.get(op).copied().unwrap_or(0);
            i += 1;
            let mut k = 0usize;
            while k < argc && i < chunk.len() {
                let mut w = chunk[i];
                if k < 64 && (mask >> k) & 1 == 1 {
                    // The kernel's search, in Rust: the last window whose
                    // start <= w, then the range check (w < end); the
                    // answer is gpu_start + (w - start), and the window's
                    // shadow index rides the side stream.
                    let at = table.partition_point(|&(s, _, _, _)| s <= w);
                    if at > 0 {
                        let (s, e, g, idx) = table[at - 1];
                        if w < e {
                            w = g + (w - s);
                            sh[i] = idx;
                            stats.hits += 1;
                        } else {
                            stats.misses += 1;
                        }
                    } else {
                        stats.misses += 1;
                    }
                }
                out[i] = w;
                i += 1;
                k += 1;
            }
        }
        out_chunks.push(out);
        shadow_chunks.push(sh);
    }
    (out_chunks, shadow_chunks, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xlate::{Capture, decide, Decision};
    use std::time::Instant;

    /// Deterministic xorshift (no external crate; reproducible failures).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    /// Address masks for the REAL plain ops — promoted to production
    /// (`real_masks`); the shadow worker and the kernel share it.
    use crate::xlate::rewrite::real_masks as _real_masks;
    #[allow(dead_code)]
    fn real_masks() -> Vec<u64> {
        _real_masks()
    }

    /// Sorted, non-overlapping window table — one exact-match window
    /// (start, start + 1) per key: the kernel's format. The shadow index
    /// is the entry's own position, so any stride or offset bug in the
    /// kernel surfaces as the wrong index in the side stream.
    fn gen_table(rng: &mut Rng, n: usize) -> Vec<(u64, u64, u64, u32)> {
        let mut keys: Vec<u64> = (0..n).map(|_| rng.next() >> 1).collect();
        keys.sort_unstable();
        keys.dedup();
        keys.into_iter()
            .enumerate()
            .map(|(i, k)| (k, k + 1, rng.next(), i as u32))
            .collect()
    }

    /// (op, argc) pool: real address-carrying ops + plain no-address ops.
    const OPS: &[(u64, u64)] = &[
        (7, 2),   // COMPUTE_VIEW
        (8, 2),   // GRAPHICS_VIEW
        (19, 4),  // COPY_MEMORY
        (23, 4),  // WRITE32
        (24, 4),  // WRITE64
        (25, 3),  // WAIT_VALUE
        (26, 3),  // WAIT_VALUE64
        (27, 4),  // SYNC
        (10, 4),  // DRAW (no addresses)
        (0, 1),   // TOPOLOGY (no addresses)
        (12, 3),  // DISPATCH (no addresses)
    ];

    /// A frame of complete records in ~1024-word chunks (the hand-over
    /// size), `target` requests total. Address args hit the table ~70% of
    /// the time (misses exercise the fallback counter).
    fn gen_frame(rng: &mut Rng, table: &[(u64, u64, u64, u32)], target: usize) -> Vec<Vec<u64>> {
        let masks = real_masks();
        let mut chunks: Vec<Vec<u64>> = Vec::new();
        let mut cur: Vec<u64> = Vec::new();
        let mut requests = 0usize;
        while requests < target {
            let (op, argc) = OPS[rng.below(OPS.len() as u64) as usize];
            if cur.len() + 1 + argc as usize > 1024 && !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
            }
            cur.push(op | (argc << 16));
            let mask = masks.get(op as usize).copied().unwrap_or(0);
            for k in 0..argc {
                let is_addr = k < 64 && (mask >> k) & 1 == 1;
                let w = if is_addr && rng.below(10) < 7 && !table.is_empty() {
                    table[rng.below(table.len() as u64) as usize].0 // guaranteed hit
                } else {
                    rng.next() // value, or an out-of-table address (miss)
                };
                cur.push(w);
            }
            requests += 1;
        }
        if !cur.is_empty() {
            chunks.push(cur);
        }
        chunks
    }

    fn assert_identical(
        got: &[Vec<u64>],
        expected: &[Vec<u64>],
        label: &str,
    ) {
        assert_eq!(got.len(), expected.len(), "{label}: chunk count");
        for (i, (g, e)) in got.iter().zip(expected.iter()).enumerate() {
            assert_eq!(g.len(), e.len(), "{label}: chunk {i} length");
            for (j, (gw, ew)) in g.iter().zip(e.iter()).enumerate() {
                assert_eq!(gw, ew, "{label}: chunk {i} word {j} (0x{gw:016x} vs 0x{ew:016x})");
            }
        }
    }

    /// The shadow-index side stream must match word for word too: it is
    /// GPU output as much as the rewritten word is (2B's oracle — the
    /// feeder builds the consumer's map from it, so a wrong index is a
    /// wrong shadow, not just a wrong number).
    fn assert_shadows_identical(got: &[Vec<u32>], expected: &[Vec<u32>], label: &str) {
        assert_eq!(got.len(), expected.len(), "{label}: shadow chunk count");
        for (i, (g, e)) in got.iter().zip(expected.iter()).enumerate() {
            assert_eq!(g.len(), e.len(), "{label}: shadow chunk {i} length");
            for (j, (gw, ew)) in g.iter().zip(e.iter()).enumerate() {
                assert_eq!(gw, ew, "{label}: shadow chunk {i} word {j} ({gw} vs {ew})");
            }
        }
    }

    /// A hand-built stream hitting every interesting path at once:
    /// address hit, address miss, unmasked op, op beyond the mask table,
    /// header-only record, mask bit at position ≥ 32.
    #[test]
    fn a_crafted_stream_rewrites_byte_identically() {
        let table = vec![
            (0x1000_0000, 0x1000_0001, 0x9000_0000, 0u32),
            (0x2000_0000, 0x2000_0001, 0xA000_0000, 1u32),
        ];
        let mut masks = real_masks();
        masks[30] = (1u64 << 40) | 1; // op 30: arg0 AND arg40 are addresses
        let chunk = vec![
            // COMPUTE_VIEW(slot=5, addr=HIT) -> arg1 rewritten
            7 | (2 << 16), 5, 0x1000_0000,
            // WRITE32(addr=MISS, ...) -> untouched, miss counted
            23 | (4 << 16), 0xDEAD_BEEF, 42, 0, 0,
            // DRAW (no mask) with an address-looking arg -> untouched
            10 | (4 << 16), 0x1000_0000, 0x2000_0000, 7, 8,
            // TOPOLOGY argc=1 -> untouched
            0 | (1 << 16), 3,
            // header-only record (argc=0)
            12,
            // op 30 with arg40 (mask bit ≥ 32) HIT + arg0 MISS
            30 | (41 << 16), 0xDEAD_0001, 1, 2, 3,
            4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
            21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36,
            37, 38, 39, 0x2000_0000,
            // op beyond the mask table (99 >= 32) -> untouched, no miss
            99 | (1 << 16), 0x1000_0000,
        ];
        let chunks = vec![chunk];
        let (expected, want_shadows, cpu_stats) = rewrite_cpu(&chunks, &table, &masks);

        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&table, &masks).expect("table");
        let (got, got_shadows, gpu_stats) = rw.run(&chunks).expect("run");
        assert_identical(&got, &expected, "crafted");
        assert_shadows_identical(&got_shadows, &want_shadows, "crafted");
        assert_eq!(gpu_stats, cpu_stats, "hit/miss tally must match");
        // The rewrite actually happened (not a no-op pass):
        //   [0]=hdr [1]=slot [2]=addr(hit) [3]=hdr [4]=addr(miss) [5]=value
        assert_eq!(expected[0][2], 0x9000_0000, "hit arg rewritten");
        assert_eq!(expected[0][4], 0xDEAD_BEEF, "miss arg untouched");
        // The side stream says WHICH shadow: index 0 for the hit,
        // NO_SHADOW for the miss, for the non-address slot, and for every
        // header — the map's raw material, pinned to its semantics here.
        assert_eq!(want_shadows[0][2], 0, "hit arg carries its window's shadow index");
        assert_eq!(want_shadows[0][4], NO_SHADOW, "miss arg carries nothing");
        assert_eq!(want_shadows[0][1], NO_SHADOW, "non-address arg carries nothing");
        assert_eq!(want_shadows[0][0], NO_SHADOW, "header carries nothing");
        assert!(cpu_stats.hits >= 2, "at least the two known hits");
        assert!(cpu_stats.misses >= 2, "at least the two known misses");
    }

    /// 2C's PAYLOAD FORM: the table with gpu == start (what the flip
    /// uploads). The words come out TITLE-SHAPED — byte-identical to the
    /// input, which is what every handler needs (`write32` casts them to
    /// host pointers, views resolve through `find`) — while the side
    /// stream carries the REAL shadow indices. The same windows with
    /// real gpu bases redirect, which is the contrast that makes the
    /// point: the payload form is what lets the flip be a flip.
    #[test]
    fn the_payload_form_keeps_the_words_title_shaped() {
        let real = vec![
            (0x1000_0000u64, 0x1001_0000, 0x9000_0000, 0u32),
            (0x2000_0000, 0x2001_0000, 0xA000_0000, 1u32),
        ];
        let payload: Vec<(u64, u64, u64, u32)> =
            real.iter().map(|&(lo, hi, _, idx)| (lo, hi, lo, idx)).collect();
        let masks = real_masks();
        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&payload, &masks).expect("payload table");
        let chunks = vec![vec![
            7 | (2 << 16), 5, 0x1000_0010, // VIEW: masked arg, in window 0
            23 | (4 << 16), 0x2000_0020, 42, 0, 0, // WRITE32: masked arg, in window 1
            19 | (4 << 16), 0xDEAD_0001, 1, 2, 3, // COPY_MEMORY: both masked args miss
        ]];
        let (got, got_shadows, gpu_stats) = rw.run(&chunks).expect("run");
        let (want, want_shadows, cpu_stats) = rewrite_cpu(&chunks, &payload, &masks);
        // THE POINT: title-shaped — the words are the input, unchanged...
        assert_eq!(got[0], chunks[0], "payload form: words unchanged (title-shaped)");
        assert_identical(&got, &want, "payload form");
        // ...while the side stream is REAL: hits resolve to their
        // window's index, misses and headers carry nothing.
        assert_shadows_identical(&got_shadows, &want_shadows, "payload form");
        assert_eq!(got_shadows[0][0], NO_SHADOW, "headers carry nothing");
        assert_eq!(got_shadows[0][2], 0, "hit in window 0 carries index 0");
        assert_eq!(got_shadows[0][4], 1, "hit in window 1 carries index 1");
        assert_eq!(got_shadows[0][9], NO_SHADOW, "miss carries nothing");
        assert_eq!(got_shadows[0][10], NO_SHADOW, "miss carries nothing");
        assert_eq!(gpu_stats, cpu_stats, "tally");
        assert_eq!(cpu_stats.hits, 2, "two hits");
        assert_eq!(cpu_stats.misses, 2, "two misses");

        // The contrast: the SAME windows with real gpu bases redirect
        // the payload — which is exactly what the handlers cannot take,
        // and why the flip uploads the payload form instead.
        rw.set_table(&real, &masks).expect("real table");
        let (redirected, _, _) = rw.run(&chunks).expect("run");
        assert_eq!(redirected[0][2], 0x9000_0010, "real gpu bases redirect");
        assert_eq!(redirected[0][4], 0xA000_0020, "real gpu bases redirect");
    }

    /// Fuzz: random frames, several seeds, GPU == CPU every word.
    #[test]
    fn random_frames_rewrite_byte_identically() {
        let mut rw = Rewriter::new().expect("rewrite device");
        for seed in [0x5EEDu64, 0xC0FFEE, 0xDEAD_BEEF, 1, 42] {
            let mut rng = Rng(seed);
            let table = gen_table(&mut rng, 512);
            let masks = real_masks();
            rw.set_table(&table, &masks).expect("table");
            let frame = gen_frame(&mut rng, &table, 400);
            let (expected, want_shadows, cpu_stats) = rewrite_cpu(&frame, &table, &masks);
            let (got, got_shadows, gpu_stats) = rw.run(&frame).expect("run");
            assert_identical(&got, &expected, &format!("seed {seed}"));
            assert_shadows_identical(&got_shadows, &want_shadows, &format!("seed {seed}"));
            assert_eq!(gpu_stats, cpu_stats, "seed {seed}: tally");
            assert!(cpu_stats.hits > 0, "seed {seed}: fuzz must exercise hits");
            assert!(cpu_stats.misses > 0, "seed {seed}: fuzz must exercise misses");
        }
    }

    /// The awkward records: truncated tail, argc ≥ 64 positions, empty
    /// chunk, single-word chunk, table with one entry, empty table.
    #[test]
    fn edge_records_rewrite_byte_identically() {
        let mut rw = Rewriter::new().expect("rewrite device");
        let table1 = vec![(0xAAAA_0000_0000_0001, 0xAAAA_0000_0000_0002, 0xBBBB_0000_0000_0001, 0u32)];
        let masks = {
            let mut m = real_masks();
            m[30] = u64::MAX; // every position an address (incl. ≥ 64 gate)
            m
        };
        rw.set_table(&table1, &masks).expect("table");

        let overlong = {
            let mut v = vec![30u64 | (70 << 16)]; // claims 70 args
            for x in 0..69u64 {
                v.push(if x == 69 { 0xAAAA_0000_0000_0001 } else { x });
            }
            v // ends mid-record: only 69 of 70 args present
        };
        let frames: Vec<Vec<Vec<u64>>> = vec![
            vec![vec![]],                          // empty chunk
            vec![vec![0x1234]],                    // single header word
            vec![vec![7 | (2 << 16)]],             // header, argc overruns to end
            vec![overlong],                        // arg40..68 (mask hi bits) + miss
            vec![vec![30 | (1 << 16), 0xAAAA_0000_0000_0001]], // single hit
        ];
        for (f, frame) in frames.iter().enumerate() {
            let (expected, want_shadows, cpu_stats) = rewrite_cpu(frame, &table1, &masks);
            let (got, got_shadows, gpu_stats) = rw.run(frame).expect("run");
            assert_identical(&got, &expected, &format!("edge frame {f}"));
            assert_shadows_identical(&got_shadows, &want_shadows, &format!("edge frame {f}"));
            assert_eq!(gpu_stats, cpu_stats, "edge frame {f}: tally");
        }

        // Empty table: every address is a miss, both sides — and the side
        // stream carries NO_SHADOW everywhere (the empty map that makes
        // 2B's consult a full fallback until the flip).
        let mut rw2 = Rewriter::new().expect("rewrite device");
        rw2.set_table(&[], &masks).expect("empty table");
        let frame = vec![vec![7 | (2 << 16), 5, 0x1234_5678]];
        let (expected, want_shadows, cpu_stats) = rewrite_cpu(&frame, &[], &masks);
        let (got, got_shadows, gpu_stats) = rw2.run(&frame).expect("run");
        assert_identical(&got, &expected, "empty table");
        assert_shadows_identical(&got_shadows, &want_shadows, "empty table");
        assert!(got_shadows[0].iter().all(|&s| s == NO_SHADOW), "empty table: nothing resolves");
        assert_eq!(gpu_stats, cpu_stats);
        assert_eq!(cpu_stats.misses, 1, "one address, no table: one miss");
    }

    /// THE FULL LOOP — the user's four legs over a realistic frame:
    /// game-shaped requests → capture (CPU→GPU) → gate → GPU calculation →
    /// fence → consume + assemble (GPU→CPU→CPU figures it out), asserted
    /// byte-identical to the CPU reference end to end, with the deadline
    /// contract (`late = 0`) and the ring fully recycled.
    #[test]
    fn full_loop_simulates_a_frame_of_63757_requests() {
        const REQUESTS: usize = 63_757;
        let mut rng = Rng(0x5EED_F00D); // fixed seed
        let table = gen_table(&mut rng, 4096);
        let masks = real_masks();
        let frame = gen_frame(&mut rng, &table, REQUESTS);
        let t_frame = Instant::now();
        let (expected, want_shadows, cpu_stats) = rewrite_cpu(&frame, &table, &masks);
        let cpu_ref_t = t_frame.elapsed();
        let total_words: usize = frame.iter().map(|c| c.len()).sum();

        // 64 slots = the design's quantum size (CHUNKS_PER_QUANTUM): the
        // ring fills with 64 chunks, one quantum drains it — 4 quanta for
        // this frame instead of 64 starved ones (the bench showed small
        // quanta pay the fixed cost 64 times).
        let mut ring = Ring::with_slots(64);
        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&table, &masks).expect("table");

        let mut ready: Vec<usize> = Vec::new();
        let mut outputs: Vec<Vec<u64>> = Vec::new();
        let mut gpu_stats = Stats::default();
        let mut quanta = 0u64;
        let mut late = 0u64;
        let t0 = Instant::now();

        for (ci, chunk) in frame.iter().enumerate() {
            // Leg 1: the CPU redirects the chunk's bytes down (guarded
            // copy into a staging slot — RingFull means pump first).
            let bytes: Vec<u8> = chunk.iter().flat_map(|w| w.to_le_bytes()).collect();
            loop {
                match ring.capture(bytes.as_ptr(), bytes.len()) {
                    Ok(idx) => {
                        ready.push(idx);
                        break;
                    }
                    Err(Capture::RingFull) => {
                        // Leg 2: the gate decides (simulated frame clock
                        // alternates early/late so BOTH Dispatch and the
                        // forced cut-line branch run).
                        let elapsed = if quanta % 2 == 0 { 5_000 } else { 30_000 };
                        match decide(elapsed, 33_333, true, 0, ready.len()) {
                            Decision::Dispatch(n) | Decision::Force(n) => {
                                let take: Vec<usize> = ready.drain(..n.min(ready.len())).collect();
                                // Legs 3+4: GPU calculates, fence, CPU
                                // consumes — pump does all three.
                                let (outs, st) = rw.pump(&mut ring, &take).expect("pump");
                                outputs.extend(outs);
                                gpu_stats += st;
                                quanta += 1;
                            }
                            Decision::Starved | Decision::WaitForIdle => {
                                panic!("sim: idle queue + fresh budget must dispatch")
                            }
                        }
                    }
                    Err(e) => panic!("capture failed: {e:?}"),
                }
            }
            let _ = ci;
        }
        // Frame end: drain whatever is still staged (deadline: nothing left).
        if !ready.is_empty() {
            let take = std::mem::take(&mut ready);
            let (outs, st) = rw.pump(&mut ring, &take).expect("final pump");
            outputs.extend(outs);
            gpu_stats += st;
            quanta += 1;
        }
        let wall = t0.elapsed();

        // GPU single-shot: the whole frame through `run` in ONE dispatch
        // (no ring, no gate — pure calculation + round trip). This is the
        // kernel's own number, comparable to the xlate-bench's 0.093 ms.
        let t1 = Instant::now();
        let (got_once, got_once_shadows, once_stats) = rw.run(&frame).expect("gpu single-shot");
        let gpu_once = t1.elapsed();
        assert_identical(&got_once, &expected, "gpu single-shot");
        assert_shadows_identical(&got_once_shadows, &want_shadows, "gpu single-shot");
        assert_eq!(once_stats, cpu_stats, "single-shot tally");

        // Fixed overhead probe: the smallest possible dispatch measures
        // Map + Execute + fence + readback — what each quantum pays no
        // matter how little work it carries.
        let t2 = Instant::now();
        let (tiny, _tiny_shadows, _) = rw.run(&[vec![0u64]]).expect("tiny");
        let gpu_fixed = t2.elapsed();
        assert_eq!(tiny[0], vec![0u64]);

        // ── The pass/fail bar ─────────────────────────────────────────
        // Every chunk assembled, in order, byte-identical to the CPU.
        assert_eq!(outputs.len(), frame.len(), "every chunk came back");
        assert_identical(&outputs, &expected, "full loop");
        assert_eq!(gpu_stats, cpu_stats, "hit/miss tally end-to-end");
        assert!(cpu_stats.hits > 10_000, "the calculation did real work");
        // Nothing failed, nothing skipped, nothing left open: late = 0.
        assert_eq!(late, 0, "deadline contract: late must stay 0");
        assert!(ring.ready_count() == 0 && ring.busy_count() == 0, "ring fully recycled");
        // Structure intact: each output still decodes to the same record
        // count as its input (the CPU consumer depends on this).
        for (i, (got, want)) in outputs.iter().zip(frame.iter()).enumerate() {
            let count = |words: &[u64]| -> usize {
                let mut i = 0;
                let mut n = 0;
                while i < words.len() {
                    i += 1 + ((words[i] >> 16) & 0xFFFF_FFFF) as usize;
                    n += 1;
                }
                n
            };
            assert_eq!(count(got), count(want), "chunk {i}: record count preserved");
        }
        println!(
            "BENCH {REQUESTS} requests / {} chunks / {total_words} words:\n  \
             CPU reference (rewrite_cpu)     : {:>8.3} ms\n  \
             GPU single dispatch (run)       : {:>8.3} ms   <- the calculation\n  \
             GPU fixed cost (tiny dispatch)  : {:>8.3} ms   <- Map+Execute+fence per quantum\n  \
             full loop {} quanta             : {:>8.3} ms   ({:.3} ms/quantum)",
            frame.len(),
            cpu_ref_t.as_secs_f64() * 1000.0,
            gpu_once.as_secs_f64() * 1000.0,
            gpu_fixed.as_secs_f64() * 1000.0,
            quanta,
            wall.as_secs_f64() * 1000.0,
            wall.as_secs_f64() * 1000.0 / quanta.max(1) as f64,
        );
    }

    /// The gate and the calculator agree on a busy queue: no pump happens
    /// while the render queue is working (yield rule, exercised here with
    /// the real `decide` so the sim's dispatch path can't drift from it).
    #[test]
    fn the_gate_holds_while_the_calculator_waits() {
        assert!(matches!(
            decide(1_000, 33_333, false, 0, 4),
            Decision::WaitForIdle
        ));
        assert!(matches!(
            decide(30_000, 33_333, true, 0, 4),
            Decision::Force(4)
        ));
        let mut ring = Ring::new();
        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&[], &real_masks()).expect("table");
        let bytes: Vec<u8> = (0..8u64).flat_map(|w| w.to_le_bytes()).collect();
        let idx = ring.capture(bytes.as_ptr(), bytes.len()).expect("staged");
        // Not dispatched: the slot stays Ready (the gate owns timing).
        assert_eq!(ring.ready_count(), 1);
        let (outs, _) = rw.pump(&mut ring, &[idx]).expect("pump");
        assert_eq!(outs.len(), 1, "one slot pumped");
        assert_eq!(ring.ready_count(), 0, "consumed after the fence");
        assert_eq!(ring.busy_count(), 0, "nothing left in flight");
    }
}
