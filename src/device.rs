use super::{
    MemoryQuery, Proc, instance_for, loader,
    spill::{Heaps, Placement},
};
use ash::vk::{self, Handle};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char},
    mem::transmute,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

// Keep small requests on the native fast path to avoid a heap query per small object.
const MIN_SPILL_BYTES: u64 = 1 << 20;

pub(super) struct Device {
    pub(super) lookup: vk::PFN_vkGetDeviceProcAddr,
    pub(super) queries: super::requirements::Queries,
    destroy: vk::PFN_vkDestroyDevice,
    allocate: vk::PFN_vkAllocateMemory,
    pub(super) heaps: Option<crate::spill::Heaps>,
    physical: vk::PhysicalDevice,
    memory: Option<MemoryQuery>,
    pending: AtomicU64,
}

static DEVICES: RwLock<BTreeMap<usize, Arc<Device>>> = RwLock::new(BTreeMap::new());

/// The caller holds a live Vulkan device. Never keep the lock while calling down.
pub(super) unsafe fn device_for(device: vk::Device) -> Option<Arc<Device>> {
    let key = unsafe { loader::key(device) };
    DEVICES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
}

// Extension availability alone does not mean the client requested paging.
unsafe fn paging_enabled(info: &vk::DeviceCreateInfo<'_>) -> bool {
    let mut n = info.p_next.cast::<vk::BaseInStructure<'_>>();
    // SAFETY: The loader provides a valid create chain, including its own link nodes.
    unsafe {
        while !n.is_null() {
            if (*n).s_type
                == vk::StructureType::PHYSICAL_DEVICE_PAGEABLE_DEVICE_LOCAL_MEMORY_FEATURES_EXT
            {
                return (*n.cast::<vk::PhysicalDevicePageableDeviceLocalMemoryFeaturesEXT<'_>>())
                    .pageable_device_local_memory
                    == vk::TRUE;
            }
            n = (*n).p_next;
        }
    }
    false
}

pub fn create_address() -> Proc {
    address!(create, vk::PFN_vkCreateDevice)
}

pub fn hook(name: &CStr) -> Proc {
    match name.to_bytes() {
        b"vkGetDeviceProcAddr" => address!(device_proc, vk::PFN_vkGetDeviceProcAddr),
        b"vkDestroyDevice" => address!(destroy, vk::PFN_vkDestroyDevice),
        b"vkAllocateMemory" => address!(allocate, vk::PFN_vkAllocateMemory),
        _ => super::requirements::hook(name),
    }
}

pub unsafe extern "system" fn device_proc(device: vk::Device, name: *const c_char) -> Proc {
    // SAFETY: The Vulkan loader passes a C string and a live device for device commands.
    unsafe {
        if device.is_null() {
            return None;
        }
        let next = device_for(device)?;
        let raw = (next.lookup)(device, name)?;
        hook(CStr::from_ptr(name)).or(Some(raw))
    }
}

unsafe extern "system" fn create(
    physical: vk::PhysicalDevice,
    info: *const vk::DeviceCreateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    result: *mut vk::Device,
) -> vk::Result {
    // SAFETY: Only the loader calls this with the matching device link structure.
    unsafe {
        let Some(instance) = instance_for(loader::key(physical)) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(link) = loader::advance_device((*info).p_next) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(lookup) = link.other else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(raw) = (link.instance)(instance.handle, c"vkCreateDevice".as_ptr()) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let start: vk::PFN_vkCreateDevice = transmute(raw);
        let status = start(physical, info, allocator, result);
        if status != vk::Result::SUCCESS {
            return status;
        }
        let device = *result;
        let get = |s: &CStr| lookup(device, s.as_ptr());
        let Some(stop) = get(c"vkDestroyDevice") else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let stop: vk::PFN_vkDestroyDevice = transmute(stop);
        let Some(alloc) = get(c"vkAllocateMemory") else {
            stop(device, allocator);
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let enabled = |name: &CStr| {
            (0..(*info).enabled_extension_count as usize)
                .any(|i| CStr::from_ptr(*(*info).pp_enabled_extension_names.add(i)) == name)
        };
        let screen = instance.display(physical);
        let memory = if screen
            && enabled(vk::EXT_MEMORY_BUDGET_NAME)
            && enabled(vk::EXT_PAGEABLE_DEVICE_LOCAL_MEMORY_NAME)
            && enabled(vk::EXT_MEMORY_PRIORITY_NAME)
            && paging_enabled(&*info)
        {
            instance.memory.or(instance.memory_khr)
        } else {
            None
        };
        let heaps = if screen {
            let Some(raw) = (instance.lookup)(
                instance.handle,
                c"vkGetPhysicalDeviceMemoryProperties".as_ptr(),
            ) else {
                stop(device, allocator);
                return vk::Result::ERROR_INITIALIZATION_FAILED;
            };
            let get: vk::PFN_vkGetPhysicalDeviceMemoryProperties = transmute(raw);
            let mut mem = vk::PhysicalDeviceMemoryProperties::default();
            get(physical, &mut mem);
            crate::spill::Heaps::new(&mem)
        } else {
            None
        };
        let next = Device {
            queries: super::requirements::Queries::load(get),
            lookup,
            destroy: stop,
            allocate: transmute::<unsafe extern "system" fn(), vk::PFN_vkAllocateMemory>(alloc),
            heaps,
            physical,
            memory,
            pending: AtomicU64::new(0),
        };
        DEVICES
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(loader::key(device), Arc::new(next));
        status
    }
}

unsafe extern "system" fn destroy(
    device: vk::Device,
    allocator: *const vk::AllocationCallbacks<'_>,
) {
    if device.is_null() {
        return;
    }
    // SAFETY: The dispatch pointer remains live through the downstream destroy.
    let key = unsafe { loader::key(device) };
    let next = DEVICES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    if let Some(next) = next {
        unsafe { (next.destroy)(device, allocator) };
    }
}

// Budget snapshots can lag concurrent submissions. Count unresolved requests
// for this device's display heap, including those that must stay local. The
// counter protects only its byte count and holds no lock across driver calls.
fn account<T>(pending: &AtomicU64, size: u64, submit: impl FnOnce(u64) -> T) -> T {
    let earlier = pending.fetch_add(size, Ordering::Relaxed);
    let result = submit(earlier);
    pending.fetch_sub(size, Ordering::Relaxed);
    result
}

impl Device {
    unsafe fn placement(
        &self,
        heaps: Heaps,
        get: MemoryQuery,
        info: &vk::MemoryAllocateInfo<'_>,
        earlier: u64,
    ) -> Placement {
        if !heaps.flexible(info.memory_type_index) || !unsafe { crate::spill::eligible(info) } {
            return Placement::NativeOnly;
        }
        let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut m = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut b);
        // SAFETY: The downstream query accepts this device and a live output chain.
        unsafe {
            get(self.physical, &mut m);
        }
        heaps.placement(&b, info.allocation_size, earlier)
    }
}

unsafe extern "system" fn allocate(
    device: vk::Device,
    info: *const vk::MemoryAllocateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::DeviceMemory,
) -> vk::Result {
    // SAFETY: Change only the memory type in a stack copy of a live allocation.
    // The mask guarantees both types work. Never retry device loss or an unknown failure.
    unsafe {
        let Some(next) = device_for(device) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(heaps) = next.heaps else {
            return (next.allocate)(device, info, allocator, out);
        };
        let request = &*info;
        let native = heaps.native(request.memory_type_index);
        let attempt = |index| {
            let adjusted = (*request).memory_type_index(index);
            (next.allocate)(device, &adjusted, allocator, out)
        };
        let size = request.allocation_size;
        let Some(get) = next.memory else {
            return attempt(native);
        };
        if size < MIN_SPILL_BYTES || !heaps.on_local_heap(request.memory_type_index) {
            return attempt(native);
        }
        account(&next.pending, size, |earlier| {
            next.placement(heaps, get, request, earlier).allocate(
                native,
                || crate::host::reserve(size),
                attempt,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_overlapping_requests_only_until_the_driver_returns() {
        let pending = AtomicU64::new(0);
        account(&pending, 8, |existing| {
            assert_eq!(existing, 0);
            std::thread::scope(|s| {
                s.spawn(|| account(&pending, 6, |bytes| assert_eq!(bytes, 8)));
            });
            assert_eq!(pending.load(Ordering::Relaxed), 8);
        });
        assert_eq!(pending.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn require_explicit_pageable_device_memory() {
        let mut paging = vk::PhysicalDevicePageableDeviceLocalMemoryFeaturesEXT::default();
        let mut other =
            vk::PhysicalDeviceMemoryPriorityFeaturesEXT::default().memory_priority(true);
        // SAFETY: The create chain contains only live Vulkan feature structures.
        unsafe {
            assert!(!paging_enabled(&vk::DeviceCreateInfo::default()));
            assert!(!paging_enabled(
                &vk::DeviceCreateInfo::default().push_next(&mut paging)
            ));
            paging.pageable_device_local_memory = vk::TRUE;
            assert!(paging_enabled(
                &vk::DeviceCreateInfo::default()
                    .push_next(&mut paging)
                    .push_next(&mut other)
            ));
        }
    }
}
