//! Quick GPU translation-capacity benchmark: can the GPU process the game's
//! per-frame request stream (63,757 API requests), and how long does a pass
//! take? Measures dispatch->fence wall time at four batch sizes:
//! one chunk (146), a small quantum (1024), a big quantum (8192), full frame.
#![allow(non_snake_case, non_upper_case_globals, clippy::all)]

use std::time::Instant;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::*;

const CALLS: u32 = 63_757;
const DESC_N: u32 = 65_536;
const TABLE_M: u32 = 1 << 20; // address-map entries (power of two)

const SRC: &str = r#"
struct Call { uint addr; uint desc; uint aux; uint pad; };
StructuredBuffer<Call> input : register(t0);
RWStructuredBuffer<Call> output : register(u0);
RWByteAddressBuffer hostmap : register(u1);
RWByteAddressBuffer slotmap : register(u2);
cbuffer N : register(b0) { uint calls; uint descn; uint tablem; };
[numthreads(128,1,1)]
void main(uint3 gid : SV_DispatchThreadID) {
    uint i = gid.x;
    if (i >= calls) return;
    Call c = input[i];
    bool ok = (c.addr >> 28) < 0xFu && c.desc < descn;
    uint page = (c.addr >> 12) & (tablem - 1);
    uint2 h = hostmap.Load2(page << 3);
    uint slot = slotmap.Load((c.desc & (descn - 1)) << 2);
    Call o;
    o.addr = ok ? (h.x + (c.addr & 0xFFFu)) : 0xFFFFFFFFu;
    o.desc = ok ? slot : 0xFFFFFFFFu;
    o.aux = c.aux;
    o.pad = 0;
    output[i] = o;
}
"#;

struct Call {
    addr: u32,
    desc: u32,
    aux: u32,
    pad: u32,
}

/// Spin until the fence reaches `v` (no event/syscall — pure measurement).
fn spin(fence: &ID3D12Fence, v: u64) {
    let mut spins: u64 = 0;
    while unsafe { fence.GetCompletedValue() } < v {
        std::hint::spin_loop();
        spins += 1;
        if spins > 8_000_000_000 {
            panic!("fence timeout waiting for {v}");
        }
    }
}

fn main() {
    // ---- device: prefer the NVIDIA adapter ------------------------------
    let factory: IDXGIFactory4 =
        unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }.expect("dxgi factory");
    let mut chosen: Option<IDXGIAdapter1> = None;
    let mut chosen_name = String::from("(default adapter)");
    for i in 0..8 {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let desc = unsafe { adapter.GetDesc1() }.unwrap_or_default();
        let name = String::from_utf16_lossy(&desc.Description);
        let name = name.trim_end_matches('\0').to_string();
        if name.contains("NVIDIA") {
            chosen_name = name;
            chosen = Some(adapter);
            break;
        }
        if chosen.is_none() && !name.is_empty() {
            chosen_name = name.clone();
            chosen = Some(adapter);
        }
    }
    let mut device: Option<ID3D12Device> = None;
    let hr = match &chosen {
        Some(a) => unsafe { D3D12CreateDevice(a, D3D_FEATURE_LEVEL_12_0, &mut device) },
        None => unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) },
    };
    hr.expect("D3D12CreateDevice");
    let device = device.expect("device");
    println!("adapter: {chosen_name}");

    // ---- shader ----------------------------------------------------------
    let mut err: Option<ID3DBlob> = None;
    let mut code: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            SRC.as_ptr().cast(),
            SRC.len(),
            None,
            None,
            None,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut err),
        )
    }
    .expect("D3DCompile");
    let code = code.expect("compiled blob");
    let dxbc: Vec<u8> = unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()) }.to_vec();

    // ---- root signature (one union: D3D12_ROOT_PARAMETER_0) --------------
    let srv = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let uav = |reg: u32| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: reg, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let consts = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 3 },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params = [consts, srv, uav(0), uav(1), uav(2)];
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        ..Default::default()
    };
    let mut rs_blob: Option<ID3DBlob> = None;
    let mut rs_err: Option<ID3DBlob> = None;
    unsafe { D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut rs_blob, Some(&mut rs_err)) }
        .expect("serialize root signature");
    let rs_blob = rs_blob.expect("rs blob");
    let rs_bytes: Vec<u8> =
        unsafe { std::slice::from_raw_parts(rs_blob.GetBufferPointer().cast::<u8>(), rs_blob.GetBufferSize()) }.to_vec();
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &rs_bytes) }.expect("root sig");

    let pso: ID3D12PipelineState = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxbc.as_ptr().cast(), BytecodeLength: dxbc.len() },
            ..Default::default()
        })
    }
    .expect("pso");

    // ---- resources --------------------------------------------------------
    let heap_upload = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let heap_default = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let heap_readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };

    let buf_desc = |bytes: u64| D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let make = |props: &D3D12_HEAP_PROPERTIES, bytes: u64, flags: D3D12_RESOURCE_FLAGS| -> ID3D12Resource {
        let mut res = None;
        unsafe {
            device
                .CreateCommittedResource(
                    props,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc(bytes),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut res,
                )
                .expect("resource")
        };
        res.expect("resource ptr")
    };

    let input = make(&heap_upload, (CALLS as usize * std::mem::size_of::<Call>()) as u64, D3D12_RESOURCE_FLAG_NONE);
    let hostmap = make(&heap_default, (TABLE_M as usize * 8) as u64, D3D12_RESOURCE_FLAG_NONE);
    let slotmap = make(&heap_default, (DESC_N as usize * 4) as u64, D3D12_RESOURCE_FLAG_NONE);
    let output = make(&heap_default, (CALLS as usize * 16) as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let readback = make(&heap_readback, (CALLS as usize * 16) as u64, D3D12_RESOURCE_FLAG_NONE);
    let map_staging = make(&heap_upload, (TABLE_M as usize * 8) as u64, D3D12_RESOURCE_FLAG_NONE);
    let slot_staging = make(&heap_upload, (DESC_N as usize * 4) as u64, D3D12_RESOURCE_FLAG_NONE);

    unsafe {
        let fill = |res: &ID3D12Resource, bytes: usize, f: &dyn Fn(usize) -> u32| {
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            res.Map(0, None, Some(&mut ptr)).expect("map");
            let p = ptr.cast::<u32>();
            for i in 0..(bytes / 4) {
                p.add(i).write_unaligned(f(i));
            }
            res.Unmap(0, None);
        };
        fill(&input, CALLS as usize * 16, &|i| match i % 4 {
            0 => 0x4000_0000u32.wrapping_add((i as u32 / 4) * 64),
            1 => (i as u32) % DESC_N,
            2 => i as u32,
            _ => 0,
        });
        fill(&map_staging, TABLE_M as usize * 8, &|i| {
            if i % 2 == 0 { 0x1000_0000 + (i as u32 / 2) * 4096 } else { 0 }
        });
        fill(&slot_staging, DESC_N as usize * 4, &|i| (i as u32) * 32 + 1);
    }

    // ---- queue + one-time table init --------------------------------------
    let queue: ID3D12CommandQueue = unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ..Default::default()
        })
    }
    .expect("queue");
    let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE) }.expect("alloc");
    let list: ID3D12GraphicsCommandList =
        unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, &pso) }.expect("list");

    let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("fence");
    let mut value = 0u64;
    let signal_and_wait = |queue: &ID3D12CommandQueue, fence: &ID3D12Fence, value: &mut u64| {
        *value += 1;
        unsafe { queue.Signal(fence, *value) }.expect("signal");
        spin(fence, *value);
    };

    unsafe {
        list.CopyBufferRegion(&hostmap, 0, &map_staging, 0, (TABLE_M * 8) as u64);
        list.CopyBufferRegion(&slotmap, 0, &slot_staging, 0, (DESC_N * 4) as u64);
        list.Close().expect("close init");
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
    }
    signal_and_wait(&queue, &fence, &mut value);

    // ---- timed runs --------------------------------------------------------
    let sizes: [u32; 4] = [146, 1024, 8192, CALLS];
    println!("\nbatch       avg(ms)   min(ms)   max(ms)   iters");
    for &n in &sizes {
        let mut times = Vec::with_capacity(30);
        for iter in 0..30 {
            unsafe {
                allocator.Reset().expect("reset");
                list.Reset(&allocator, &pso).expect("re-record");
                list.SetComputeRootSignature(&root);
                list.SetComputeRoot32BitConstants(0, 3, std::ptr::from_ref(&[n, DESC_N, TABLE_M]).cast(), 0);
                list.SetComputeRootShaderResourceView(1, input.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(3, hostmap.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(4, slotmap.GetGPUVirtualAddress());
                let groups = n.div_ceil(128);
                list.Dispatch(groups, 1, 1);
                if iter == 0 {
                    list.CopyBufferRegion(&readback, 0, &output, 0, (n as usize * 16) as u64);
                }
                list.Close().expect("close run");
            }
            let t0 = Instant::now();
            unsafe { queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]) };
            value += 1;
            unsafe { queue.Signal(&fence, value) }.expect("signal");
            spin(&fence, value);
            times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let avg = times.iter().sum::<f64>() / times.len() as f64;
        let mn = times.iter().cloned().fold(f64::MAX, f64::min);
        let mx = times.iter().cloned().fold(f64::MIN, f64::max);
        println!("{n:<10} {avg:<10.4} {mn:<10.4} {mx:<10.4} {}", times.len());
    }

    // ---- one verification pass --------------------------------------------
    unsafe {
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut ptr)).expect("map readback");
        let p = ptr.cast::<u32>();
        let mut ok = 0;
        let mut bad = 0;
        for &i in &[0u32, 1, 1234, 32767, CALLS - 1] {
            let base = (i as usize) * 4;
            let addr = p.add(base).read_unaligned();
            let desc = p.add(base + 1).read_unaligned();
            if addr != 0xFFFF_FFFF && desc != 0xFFFF_FFFF {
                let expect_addr =
                    (0x1000_0000 + ((0x4000_0000 + i * 64) >> 12) * 4096) + ((0x4000_0000 + i * 64) & 0xFFF);
                // fill() writes by WORD index: the desc word of call i sits at word 4i+1
                let expect_slot = (((4 * i + 1) % DESC_N) * 32 + 1) as u64;
                if addr == expect_addr && desc as u64 == expect_slot {
                    ok += 1
                } else {
                    bad += 1;
                    println!("  mismatch i={i}: addr {addr:#x} (want {expect_addr:#x}) desc {desc} (want {expect_slot})");
                }
            } else {
                bad += 1;
            }
        }
        readback.Unmap(0, None);
        println!("\nverify: {ok} ok, {bad} bad");
    }

    println!("\ndone.");
}
