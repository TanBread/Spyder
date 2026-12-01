//! The no-op highway — the physical round trip, proven byte-for-byte:
//! staged slot -> GPU compute (passthrough) -> fence -> read back -> the
//! bytes that come out are EXACTLY what went in. This is the road the real
//! translation kernel will drive on; today it runs an identity kernel so the
//! surrounding machinery (gatekeeper -> dispatch -> fence-before-read ->
//! consume) is provable before any translating exists.
//!
//! The kernel pattern follows `host/awake.rs` (in-tree canonical compute
//! dispatch); the spin-fence follows the xlate-bench (no event/syscall in
//! the measured path).

use super::{COUNTERS, Ring};
use std::sync::atomic::Ordering;
use windows::core::Interface;
use std::time::Instant;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{Common::DXGI_SAMPLE_DESC, *};

const PASSTHRU: &str = r#"
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
cbuffer N : register(b0) { uint total; };
[numthreads(128,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint b = id.x * 4u;
    if (b >= total) return;
    if (b + 4u <= total) {
        dst.Store4(b, src.Load4(b));
    } else {
        for (uint k = 0u; b + k < total; k++) dst.Store(b + k, src.Load(b + k));
    }
}
"#;

#[derive(Debug)]
pub(crate) enum Error {
    Device(&'static str),
    Readback,
    /// Caller handed the pump a slot that isn't staged/aligned — a bug at
    /// our end, never the title's (refused, not guessed at).
    Malformed(&'static str),
}

/// One quantum pumped through the GPU. Sizes are exact; the identity kernel
/// plus the byte-assert make ANY divergence (ordering, tearing, stale reads)
/// a hard test failure.
pub(crate) struct Highway {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    input: Option<ID3D12Resource>,
    output: Option<ID3D12Resource>,
    readback: Option<ID3D12Resource>,
    capacity: u64,
    fence: ID3D12Fence,
    value: u64,
}

impl Highway {
    /// A D3D12 device: NVIDIA first (the card the game renders on), WARP
    /// fallback so tests never silently skip on a machine without one.
    /// Shared by every xlate pipeline (highway, the rewrite kernel).
    pub(crate) fn device() -> Result<ID3D12Device, Error> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        let factory: IDXGIFactory4 =
            unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }
                .map_err(|_| Error::Device("factory"))?;
        let mut adapter: Option<IDXGIAdapter1> = None;
        for i in 0..8 {
            if let Ok(a) = unsafe { factory.EnumAdapters1(i) } {
                let desc = unsafe { a.GetDesc1() }.unwrap_or_default();
                let name = String::from_utf16_lossy(&desc.Description);
                if name.contains("NVIDIA") {
                    adapter = Some(a);
                    break;
                }
            }
        }
        let adapter = match adapter {
            Some(a) => a,
            None => unsafe { factory.EnumWarpAdapter() }.map_err(|_| Error::Device("adapter"))?,
        };
        let mut dev: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut dev) }
            .map_err(|_| Error::Device("device"))?;
        dev.ok_or(Error::Device("device ptr"))
    }

    /// Own device + compute queue (test-stable; WARP fallback so the proof
    /// runs on any machine, GPU or not).
    pub(crate) fn new() -> Result<Highway, Error> {
        let device = Self::device()?;

        let code = unsafe {
            crate::host::compile(
                PASSTHRU,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
        }
        .map_err(|_| Error::Device("compile"))?;

        // The root layout: constants(b0=total), SRV t0, UAV u0.
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 1 },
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
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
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
        // The keyword in PASSTHRU has no [RootSignature] attribute: the
        // serialized signature above is what we bind.
        let root: ID3D12RootSignature =
            unsafe { device.CreateRootSignature(0, &bytes) }.map_err(|_| Error::Device("root sig"))?;

        // With the embedded-attribute style unavailable here, make the PSO
        // from the same blob (PASSTHRU carries no attribute, so use the
        // explicit signature for BOTH — as above).
        let dxbc = code;
        let pso: ID3D12PipelineState = unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxbc.as_ptr().cast(), BytecodeLength: dxbc.len() },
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

        Ok(Highway {
            device,
            queue,
            allocator,
            list,
            root,
            pso,
            input: None,
            output: None,
            readback: None,
            capacity: 0,
            fence,
            value: 0,
        })
    }

    fn ensure(&mut self, bytes: u64) -> Result<(), Error> {
        if self.capacity >= bytes {
            return Ok(());
        }
        let bytes = bytes.max(256);
        let make = |device: &ID3D12Device,
                    props: D3D12_HEAP_PROPERTIES,
                    flags: D3D12_RESOURCE_FLAGS|
         -> Option<ID3D12Resource> {
            let mut r = None;
            unsafe {
                device
                    .CreateCommittedResource(
                        &props,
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
                    .ok()
            };
            r
        };
        let upload = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let def = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let back = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        self.input = Some(make(&self.device, upload, D3D12_RESOURCE_FLAG_NONE).ok_or(Error::Device("input"))?);
        self.output = Some(
            make(&self.device, def, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).ok_or(Error::Device("output"))?,
        );
        self.readback = Some(make(&self.device, back, D3D12_RESOURCE_FLAG_NONE).ok_or(Error::Device("readback"))?);
        self.capacity = bytes;
        Ok(())
    }

    fn spin(&self) {
        let mut spins = 0u64;
        // SAFETY: plain query on a live fence (same pattern as host.rs).
        while unsafe { self.fence.GetCompletedValue() } < self.value {
            std::hint::spin_loop();
            spins += 1;
            if spins > 8_000_000_000 {
                panic!("xlate highway fence timeout");
            }
        }
    }

    /// Pump a quantum of READY slots through the GPU and hand their bytes
    /// back (consumed only after the fence — the step-③ invariant, enforced
    /// again here in the physical path).
    pub(crate) fn pump(&mut self, ring: &mut Ring, indices: &[usize]) -> Result<Vec<Vec<u8>>, Error> {
        if indices.is_empty() {
            return Ok(Vec::new());
        }
        // Every slot: Ready -> InFlight, or the caller gave us a bad index.
        for &i in indices {
            if !ring.mark_in_flight(i) {
                for &j in indices {
                    ring.release_unflown(j);
                }
                return Err(Error::Readback);
            }
        }
        let total: usize = indices.iter().map(|&i| ring.slot_len(i)).sum();
        self.ensure(total as u64)?;

        // Stage the exact bytes into the upload input (CPU write, then the
        // GPU reads it — the bench proved this shape).
        unsafe {
            let input = self.input.as_ref().unwrap();
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            input.Map(0, None, Some(&mut ptr)).map_err(|_| Error::Device("map input"))?;
            let mut at = 0usize;
            for &i in indices {
                let bytes = ring.slot_bytes(i);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>().add(at), bytes.len());
                at += bytes.len();
            }
            input.Unmap(0, None);
        }

        unsafe {
            self.allocator.Reset().ok();
            self.list.Reset(&self.allocator, &self.pso).ok();
            let input = self.input.as_ref().unwrap();
            let output = self.output.as_ref().unwrap();
            let readback = self.readback.as_ref().unwrap();
            self.list.SetComputeRootSignature(&self.root);
            self.list.SetComputeRoot32BitConstant(0, total as u32, 0);
            self.list.SetComputeRootShaderResourceView(1, input.GetGPUVirtualAddress());
            self.list.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
            self.list.Dispatch((total as u32).div_ceil(4 * 128).max(1), 1, 1);
            // UAV writes must be visible to the copy: an explicit barrier
            // (state promotion does NOT cover UAV -> copy transitions).
            let barrier = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: `output` lives past the barrier call
                        // (alias_rt.rs transmute_copy pattern).
                        pResource: std::mem::transmute_copy(output),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            };
            self.list.ResourceBarrier(&[barrier]);
            self.list.CopyBufferRegion(readback, 0, output, 0, total as u64);
            // Back to COMMON: a second pump must find it there so D3D12 can
            // promote it to UAV again (COPY_SOURCE -> UAV is not a legal
            // promotion — without this, run 2 writes into a stale state).
            let back = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(output),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_COMMON,
                    }),
                },
            };
            self.list.ResourceBarrier(&[back]);
            self.list.Close().ok();
        }

        let t0 = Instant::now();
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(self.list.cast::<ID3D12CommandList>().unwrap())]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value).ok();
        }
        self.spin();
        let _elapsed = t0.elapsed();

        // Consume: ONLY now, after the fence — step ③.
        let mut out = Vec::with_capacity(indices.len());
        unsafe {
            let readback = self.readback.as_ref().unwrap();
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).map_err(|_| Error::Device("map readback"))?;
            let base = ptr.cast::<u8>();
            let mut at = 0usize;
            for &i in indices {
                let n = ring.slot_len(i);
                let mut buf = vec![0u8; n];
                std::ptr::copy_nonoverlapping(base.add(at), buf.as_mut_ptr(), n);
                at += n;
                // The identity proof: what came back == what went in.
                if ring.take_ready(i, true).map(|b| b != buf.as_slice()).unwrap_or(true) {
                    readback.Unmap(0, None);
                    for &j in indices {
                        ring.release_unflown(j);
                    }
                    return Err(Error::Readback);
                }
                COUNTERS.dispatched.fetch_add(1, Ordering::Relaxed);
                out.push(buf);
            }
            readback.Unmap(0, None);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xlate::{budget_us, decide};

    /// THE ROUND TRIP: capture -> pump (GPU identity) -> byte-identical out.
    /// Fails LOUDLY if the device can't be made — a silent skip is what
    /// once hid a broken pipeline behind a green checkmark.
    #[test]
    fn the_highway_round_trips_bytes_through_the_gpu() {
        let mut ring = Ring::new();
        let mut road = Highway::new().expect("highway device (NVIDIA or WARP) must exist");

        let chunks: Vec<Vec<u8>> = (0..3u32)
            .map(|c| (0..900u32 + c * 137).map(|i| ((i * 7 + c) % 253) as u8).collect())
            .collect();
        let mut staged = Vec::new();
        for chunk in &chunks {
            staged.push(ring.capture(chunk.as_ptr(), chunk.len()).expect("staged"));
        }
        let returned = road.pump(&mut ring, &staged).expect("pumped");
        assert_eq!(returned.len(), chunks.len());
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(&returned[i], chunk, "byte-identical through the GPU");
        }
        // Slots recycled: the ring accepts new work after consumption.
        assert_eq!(ring.ready_count(), 0);
        let probe: Vec<u8> = vec![9u8; 32];
        assert!(ring.capture(probe.as_ptr(), probe.len()).is_ok());
    }

    /// The gate and the highway agree: a busy queue means no pump happens
    /// (the decision layer decides; the highway only executes).
    #[test]
    fn the_gate_refuses_while_the_highway_waits() {
        let frame = 33_333u64;
        assert!(matches!(decide(0, frame, false, 0, 10), crate::xlate::Decision::WaitForIdle));
        assert!(budget_us() > 0, "budget is a real number");
    }
}
