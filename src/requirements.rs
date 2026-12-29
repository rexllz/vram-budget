//! Translate the memory type bits at each Linux Vulkan query entry point.
//! The two special import queries and video sessions have result codes and
//! separate output formats. They never advertise the extra memory choice.
use super::{Proc, device::device_for};
use ash::vk;
use std::{
    ffi::{CStr, c_void},
    mem::transmute,
};

trait Mask {
    fn mask(&mut self) -> &mut u32;
}

impl Mask for vk::MemoryRequirements {
    fn mask(&mut self) -> &mut u32 {
        &mut self.memory_type_bits
    }
}

impl Mask for vk::MemoryRequirements2<'_> {
    fn mask(&mut self) -> &mut u32 {
        self.memory_requirements.mask()
    }
}

// Generate the per-device dispatch table and typed wrappers from the same list.
// A resource query can be hot while streaming. Resolve each address only once.
macro_rules! queries {
    ($($id:ident, $name:literal, $sig:ty, $input:ty, $out:ty, $ordinary:expr;)*) => {
        pub(super) struct Queries {
            $($id: Option<$sig>,)*
        }

        impl Queries {
            pub(super) unsafe fn load(get: impl Fn(&CStr) -> Proc) -> Self {
                // SAFETY: Each signature below is the Vulkan ABI of its command.
                Self { $($id: unsafe { transmute::<Proc, Option<$sig>>(get($name)) },)* }
            }
        }

        $(
            unsafe extern "system" fn $id(device: vk::Device, input: $input, out: *mut $out) {
                // SAFETY: The caller supplies the device and valid output for this
                // command. The downstream function fills it before we read the mask.
                unsafe {
                    let Some(next) = device_for(device) else { return };
                    let Some(call) = next.queries.$id else { return };
                    call(device, input, out);
                    if let Some(h) = next.heaps {
                        let mask = (*out).mask();
                        *mask = h.mask(*mask, $ordinary);
                    }
                }
            }
        )*

        pub(super) fn hook(name: &CStr) -> Proc {
            match name.to_bytes() {
                b"vkGetMemoryFdPropertiesKHR" => address!(fd, vk::PFN_vkGetMemoryFdPropertiesKHR),
                b"vkGetMemoryHostPointerPropertiesEXT" => address!(host, vk::PFN_vkGetMemoryHostPointerPropertiesEXT),
                b"vkGetVideoSessionMemoryRequirementsKHR" => address!(video, vk::PFN_vkGetVideoSessionMemoryRequirementsKHR),
                $(_ if name == $name => address!($id, $sig),)*
                _ => None,
            }
        }
    }
}

// The EXT generated commands extension postdates these ash bindings.
// Pass its input structure through as an opaque pointer.
type Generated =
    unsafe extern "system" fn(vk::Device, *const c_void, *mut vk::MemoryRequirements2<'_>);

queries! {
    image, c"vkGetImageMemoryRequirements", vk::PFN_vkGetImageMemoryRequirements,
        vk::Image, vk::MemoryRequirements, true;
    buffer, c"vkGetBufferMemoryRequirements", vk::PFN_vkGetBufferMemoryRequirements,
        vk::Buffer, vk::MemoryRequirements, true;
    image2, c"vkGetImageMemoryRequirements2", vk::PFN_vkGetImageMemoryRequirements2,
        *const vk::ImageMemoryRequirementsInfo2<'_>, vk::MemoryRequirements2<'_>, true;
    image2_khr, c"vkGetImageMemoryRequirements2KHR", vk::PFN_vkGetImageMemoryRequirements2,
        *const vk::ImageMemoryRequirementsInfo2<'_>, vk::MemoryRequirements2<'_>, true;
    buffer2, c"vkGetBufferMemoryRequirements2", vk::PFN_vkGetBufferMemoryRequirements2,
        *const vk::BufferMemoryRequirementsInfo2<'_>, vk::MemoryRequirements2<'_>, true;
    buffer2_khr, c"vkGetBufferMemoryRequirements2KHR", vk::PFN_vkGetBufferMemoryRequirements2,
        *const vk::BufferMemoryRequirementsInfo2<'_>, vk::MemoryRequirements2<'_>, true;
    device_image, c"vkGetDeviceImageMemoryRequirements", vk::PFN_vkGetDeviceImageMemoryRequirements,
        *const vk::DeviceImageMemoryRequirements<'_>, vk::MemoryRequirements2<'_>, true;
    device_image_khr, c"vkGetDeviceImageMemoryRequirementsKHR", vk::PFN_vkGetDeviceImageMemoryRequirements,
        *const vk::DeviceImageMemoryRequirements<'_>, vk::MemoryRequirements2<'_>, true;
    device_buffer, c"vkGetDeviceBufferMemoryRequirements", vk::PFN_vkGetDeviceBufferMemoryRequirements,
        *const vk::DeviceBufferMemoryRequirements<'_>, vk::MemoryRequirements2<'_>, true;
    device_buffer_khr, c"vkGetDeviceBufferMemoryRequirementsKHR", vk::PFN_vkGetDeviceBufferMemoryRequirements,
        *const vk::DeviceBufferMemoryRequirements<'_>, vk::MemoryRequirements2<'_>, true;
    acceleration, c"vkGetAccelerationStructureMemoryRequirementsNV", vk::PFN_vkGetAccelerationStructureMemoryRequirementsNV,
        *const vk::AccelerationStructureMemoryRequirementsInfoNV<'_>, vk::MemoryRequirements2<'_>, false;
    indirect, c"vkGetPipelineIndirectMemoryRequirementsNV", vk::PFN_vkGetPipelineIndirectMemoryRequirementsNV,
        *const vk::ComputePipelineCreateInfo<'_>, vk::MemoryRequirements2<'_>, false;
    commands, c"vkGetGeneratedCommandsMemoryRequirementsNV", vk::PFN_vkGetGeneratedCommandsMemoryRequirementsNV,
        *const vk::GeneratedCommandsMemoryRequirementsInfoNV<'_>, vk::MemoryRequirements2<'_>, false;
    generated, c"vkGetGeneratedCommandsMemoryRequirementsEXT", Generated,
        *const c_void, vk::MemoryRequirements2<'_>, false;
}

unsafe extern "system" fn fd(
    device: vk::Device,
    ty: vk::ExternalMemoryHandleTypeFlags,
    fd: i32,
    out: *mut vk::MemoryFdPropertiesKHR<'_>,
) -> vk::Result {
    // SAFETY: Forward the live Vulkan arguments to the matching entry point.
    // Read only entries the driver reports as successfully written.
    unsafe {
        let Some(next) = device_for(device) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(raw) = (next.lookup)(device, c"vkGetMemoryFdPropertiesKHR".as_ptr()) else {
            return vk::Result::ERROR_EXTENSION_NOT_PRESENT;
        };
        let call: vk::PFN_vkGetMemoryFdPropertiesKHR = transmute(raw);
        let status = call(device, ty, fd, out);
        if status == vk::Result::SUCCESS
            && let Some(h) = next.heaps
        {
            (*out).memory_type_bits = h.mask((*out).memory_type_bits, false);
        }
        status
    }
}

unsafe extern "system" fn host(
    device: vk::Device,
    ty: vk::ExternalMemoryHandleTypeFlags,
    ptr: *const c_void,
    out: *mut vk::MemoryHostPointerPropertiesEXT<'_>,
) -> vk::Result {
    // SAFETY: Forward the live Vulkan arguments to the matching entry point.
    // Read only entries the driver reports as successfully written.
    unsafe {
        let Some(next) = device_for(device) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(raw) = (next.lookup)(device, c"vkGetMemoryHostPointerPropertiesEXT".as_ptr())
        else {
            return vk::Result::ERROR_EXTENSION_NOT_PRESENT;
        };
        let call: vk::PFN_vkGetMemoryHostPointerPropertiesEXT = transmute(raw);
        let status = call(device, ty, ptr, out);
        if status == vk::Result::SUCCESS
            && let Some(h) = next.heaps
        {
            (*out).memory_type_bits = h.mask((*out).memory_type_bits, false);
        }
        status
    }
}

unsafe extern "system" fn video(
    device: vk::Device,
    session: vk::VideoSessionKHR,
    count: *mut u32,
    out: *mut vk::VideoSessionMemoryRequirementsKHR<'_>,
) -> vk::Result {
    // SAFETY: Forward the live Vulkan arguments to the matching entry point.
    // Read only entries the driver reports as successfully written.
    unsafe {
        let Some(next) = device_for(device) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let Some(raw) = (next.lookup)(device, c"vkGetVideoSessionMemoryRequirementsKHR".as_ptr())
        else {
            return vk::Result::ERROR_EXTENSION_NOT_PRESENT;
        };
        let call: vk::PFN_vkGetVideoSessionMemoryRequirementsKHR = transmute(raw);
        let status = call(device, session, count, out);
        if matches!(status, vk::Result::SUCCESS | vk::Result::INCOMPLETE)
            && !out.is_null()
            && let Some(h) = next.heaps
        {
            for i in 0..*count as usize {
                let m = &mut (*out.add(i)).memory_requirements.memory_type_bits;
                *m = h.mask(*m, false);
            }
        }
        status
    }
}
