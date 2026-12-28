//! Exercise residency for one temporary node-0 heap in the GPU report worker.
use std::fmt::Write;
use windows::{
    core::Interface,
    Win32::Graphics::{
        Direct3D12::{
            ID3D12Device, ID3D12Heap, ID3D12Pageable, D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT,
            D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
        },
        Dxgi::{IDXGIAdapter3, DXGI_MEMORY_SEGMENT_GROUP_LOCAL},
    },
};

const HEAP_BYTES: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;

#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Passed {
        before: u64,
        resident: Option<u64>,
        released: Option<u64>,
    },
    Skipped(&'static str),
    Failed(&'static str),
}

impl Outcome {
    pub(super) fn append(self, text: &mut String) {
        let _ = write!(
            text,
            "\r\n    D3D12 heap residency • node 0 • {} KiB • ",
            HEAP_BYTES / 1024
        );
        match self {
            Self::Passed {
                before,
                resident,
                released,
            } => {
                text.push_str("passed");
                let _ = write!(
                    text,
                    "\r\n    DXGI local usage for Astra host (bytes) • before {before}"
                );
                for (label, usage) in [("resident", resident), ("released", released)] {
                    if let Some(bytes) = usage {
                        let _ = write!(text, " • {label} {bytes}");
                    } else {
                        let _ = write!(text, " • {label} unavailable");
                    }
                }
            }
            Self::Skipped(reason) => {
                let _ = write!(text, "skipped • {reason}");
            }
            Self::Failed(stage) => {
                let _ = write!(text, "unavailable • {stage} failed");
            }
        }
    }
}

pub(super) fn check(
    device: &ID3D12Device,
    adapter: Option<&IDXGIAdapter3>,
    node_count: u32,
) -> Outcome {
    if node_count == 0 {
        return Outcome::Skipped("D3D12 node unavailable");
    }
    let sample = || super::super::memory(adapter, DXGI_MEMORY_SEGMENT_GROUP_LOCAL);
    let Some(baseline) = sample() else {
        return Outcome::Skipped("DXGI local budget unavailable");
    };
    if baseline.Budget.saturating_sub(baseline.CurrentUsage) < HEAP_BYTES {
        return Outcome::Skipped("insufficient DXGI local budget");
    }

    let desc = D3D12_HEAP_DESC {
        SizeInBytes: HEAP_BYTES,
        Alignment: HEAP_BYTES,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        },
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT,
    };
    let mut heap = None::<ID3D12Heap>;
    if unsafe { device.CreateHeap(&desc, &mut heap) }.is_err() {
        return Outcome::Failed("heap creation");
    }
    let Some(pageable) = heap.and_then(|heap| heap.cast::<ID3D12Pageable>().ok()) else {
        return Outcome::Failed("heap interface query");
    };
    let objects = [Some(pageable)];
    // MakeResident is synchronous. The heap is never submitted to the GPU,
    // so eviction and release require no queue, fence or wait loop.
    if unsafe { device.MakeResident(&objects) }.is_err() {
        return Outcome::Failed("MakeResident");
    }
    let resident = sample().map(|info| info.CurrentUsage);
    if unsafe { device.Evict(&objects) }.is_err() {
        return Outcome::Failed("Evict");
    }
    drop(objects);
    Outcome::Passed {
        before: baseline.CurrentUsage,
        resident,
        released: sample().map(|info| info.CurrentUsage),
    }
}
