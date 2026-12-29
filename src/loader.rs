//! Loader interface v2 from Khronos' vk_layer.h. Ash supplies the public Vulkan ABI.
use ash::vk;
use std::ffi::c_void;

pub type Lookup = vk::PFN_vkGetInstanceProcAddr;

#[repr(C)]
struct Interface {
    kind: i32,
    next: *mut c_void,
    version: u32,
    instance: Option<Lookup>,
    device: Option<vk::PFN_vkGetDeviceProcAddr>,
    physical: Option<Lookup>,
}

// The loader discovers this symbol before building the two dispatch chains.
#[unsafe(export_name = "vkNegotiateLoaderLayerInterfaceVersion")]
unsafe extern "system" fn negotiate(interface: *mut Interface) -> vk::Result {
    // SAFETY: Vulkan hands us a writable VkNegotiateLayerInterface.
    let Some(i) = (unsafe { interface.as_mut() }) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    // LAYER_NEGOTIATE_INTERFACE_STRUCT and the first version with physical device lookup.
    if i.kind != 1 || i.version < 2 {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    i.version = 2;
    i.instance = Some(super::instance_proc);
    i.device = Some(super::device::device_proc);
    i.physical = Some(super::physical_proc);
    vk::Result::SUCCESS
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Link<T = Lookup> {
    next: *mut Link<T>,
    pub instance: Lookup,
    pub other: Option<T>,
}

// Only the VK_LAYER_LINK_INFO arm of the loader's union is accessed.
#[repr(C)]
struct Chain<T = Lookup> {
    kind: vk::StructureType,
    next: *const c_void,
    function: i32,
    link: *mut Link<T>,
}

/// Take this layer's link and advance the loader's cursor before calling down.
/// The caller supplies the matching loader chain from instance or device creation.
unsafe fn take<T: Copy>(mut node: *const c_void, kind: vk::StructureType) -> Option<Link<T>> {
    // SAFETY: Every chain element starts with sType and pNext. Only the loader's
    // own VK_LAYER_LINK_INFO (function zero) has a writable link field.
    unsafe {
        while !node.is_null() {
            let chain = node.cast::<Chain<T>>();
            if (*chain).kind == kind && (*chain).function == 0 {
                let slot = chain.cast_mut();
                let link = *(*slot).link.as_ref()?;
                (*slot).link = link.next;
                return Some(link);
            }
            node = (*chain).next;
        }
    }
    None
}

/// The caller supplies the live pNext chain from vkCreateInstance.
pub unsafe fn advance(node: *const c_void) -> Option<Link> {
    unsafe { take(node, vk::StructureType::LOADER_INSTANCE_CREATE_INFO) }
}

/// The caller supplies the live pNext chain from vkCreateDevice.
pub unsafe fn advance_device(node: *const c_void) -> Option<Link<vk::PFN_vkGetDeviceProcAddr>> {
    unsafe { take(node, vk::StructureType::LOADER_DEVICE_CREATE_INFO) }
}

/// Vulkan instances and their physical devices have the same first (dispatch) pointer.
/// Only call with a live, dispatchable instance or physical device.
pub unsafe fn key(handle: impl vk::Handle) -> usize {
    // SAFETY: The loader owns this pointer and keeps it valid for the handle's lifetime.
    unsafe { (handle.as_raw() as *const usize).read() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiate_both_dispatch_chains_and_reject_bad_interfaces() {
        let mut i = Interface {
            kind: 1,
            next: std::ptr::null_mut(),
            version: 5,
            instance: None,
            device: None,
            physical: None,
        };
        // SAFETY: The pointer is null or refers to a writable interface.
        unsafe {
            assert!(negotiate(std::ptr::null_mut()) == vk::Result::ERROR_INITIALIZATION_FAILED);
            assert!(negotiate(&mut i) == vk::Result::SUCCESS);
            assert_eq!(i.version, 2);
            assert!(i.instance.is_some() && i.device.is_some() && i.physical.is_some());
            i.version = 1;
            assert!(negotiate(&mut i) == vk::Result::ERROR_INITIALIZATION_FAILED);
            i.version = 2;
            i.kind = 0;
            assert!(negotiate(&mut i) == vk::Result::ERROR_INITIALIZATION_FAILED);
        }
    }

    #[test]
    fn pass_only_the_current_link_and_skip_other_nodes() {
        let mut end: Link = Link {
            next: std::ptr::null_mut(),
            instance: super::super::instance_proc,
            other: None,
        };
        let mut link = Link {
            next: &mut end,
            ..end
        };
        let mut chain = Chain {
            kind: vk::StructureType::LOADER_INSTANCE_CREATE_INFO,
            next: std::ptr::null(),
            function: 0,
            link: &mut link,
        };
        let other: Chain = Chain {
            function: 3,
            next: (&raw mut chain).cast(),
            link: std::ptr::null_mut(),
            kind: chain.kind,
        };
        // SAFETY: The nodes are live for this whole call, including the writable loader node.
        let first = unsafe { advance((&raw const other).cast()).unwrap() };
        assert_eq!(chain.link, &raw mut end);
        assert_eq!(first.next, chain.link);
        assert!(unsafe { advance(std::ptr::null()) }.is_none());
    }
}
