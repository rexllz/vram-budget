//! Vulkan memory placement for display GPUs.
mod display;
mod host;
mod loader;
mod pressure;
mod spill;

use ash::vk::{self, Handle};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char},
    mem::transmute,
    path::Path,
    sync::{Arc, Mutex, RwLock},
    time::Instant,
};

type MemoryQuery = vk::PFN_vkGetPhysicalDeviceMemoryProperties2;
type PropertiesQuery = vk::PFN_vkGetPhysicalDeviceProperties2;
type Proc = vk::PFN_vkVoidFunction;

struct Instance {
    handle: vk::Instance,
    lookup: loader::Lookup,
    physical: Option<loader::Lookup>,
    destroy: vk::PFN_vkDestroyInstance,
    memory: Option<MemoryQuery>,
    memory_khr: Option<MemoryQuery>,
    properties: Option<PropertiesQuery>,
    reserve: spill::Reserve,
    learned: Mutex<spill::Learned>,
    devices: Mutex<BTreeMap<u64, bool>>,
}

// Do not hold locks across a call into the driver or another layer.
static INSTANCES: RwLock<BTreeMap<usize, Arc<Instance>>> = RwLock::new(BTreeMap::new());

fn instance_for(key: usize) -> Option<Arc<Instance>> {
    INSTANCES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
}

// A Vulkan proc address erases the signature. Require the hook's exact ABI before erasing it.
macro_rules! address {
    ($function:ident, $signature:ty) => {{
        let f: $signature = $function;
        // SAFETY: Each entry below pairs a Vulkan function name with its PFN type.
        Some(unsafe { transmute::<$signature, unsafe extern "system" fn()>(f) })
    }};
}

mod device;
mod requirements;

fn wrap_memory_query(name: &CStr, next: &Instance) -> Proc {
    match name.to_bytes() {
        b"vkGetPhysicalDeviceMemoryProperties" if next.properties.is_some() => {
            address!(legacy, vk::PFN_vkGetPhysicalDeviceMemoryProperties)
        }
        b"vkGetPhysicalDeviceMemoryProperties2" if next.memory.is_some() => {
            address!(memory, MemoryQuery)
        }
        b"vkGetPhysicalDeviceMemoryProperties2KHR" if next.memory_khr.is_some() => {
            address!(memory_khr, MemoryQuery)
        }
        _ => None,
    }
}

unsafe extern "system" fn instance_proc(instance: vk::Instance, name: *const c_char) -> Proc {
    // SAFETY: Vulkan supplies a NUL-terminated entry point name and either a live
    // instance or a null handle to look up global functions.
    let command = unsafe { CStr::from_ptr(name) };
    match command.to_bytes() {
        b"vkGetInstanceProcAddr" => return address!(instance_proc, loader::Lookup),
        b"vkCreateInstance" => return address!(create, vk::PFN_vkCreateInstance),
        _ if instance.is_null() => return None,
        b"vkDestroyInstance" => return address!(destroy, vk::PFN_vkDestroyInstance),
        b"vkCreateDevice" => return device::create_address(),
        _ => {}
    }
    let next = instance_for(unsafe { loader::key(instance) })?;
    // SAFETY: The next function belongs to this instance. Forward other commands unchanged.
    wrap_memory_query(command, &next).or_else(|| {
        let raw = unsafe { (next.lookup)(instance, name) }?;
        device::hook(command).or(Some(raw))
    })
}

unsafe extern "system" fn physical_proc(instance: vk::Instance, name: *const c_char) -> Proc {
    if instance.is_null() {
        return None;
    }
    // SAFETY: Same handle and command name contract as instance_proc. The physical
    // lookup must never report unknown device commands as physical commands.
    let next = instance_for(unsafe { loader::key(instance) })?;
    wrap_memory_query(unsafe { CStr::from_ptr(name) }, &next)
        .or_else(|| unsafe { next.physical?(instance, name) })
}

/// The extension pointers must refer to live C strings as specified by vkCreateInstance.
unsafe fn graphics(info: &vk::InstanceCreateInfo<'_>) -> bool {
    (0..info.enabled_extension_count as usize).any(|i| {
        // SAFETY: The extension array and its C strings are valid during vkCreateInstance.
        unsafe { CStr::from_ptr(*info.pp_enabled_extension_names.add(i)) == vk::KHR_SURFACE_NAME }
    })
}

unsafe extern "system" fn create(
    info: *const vk::InstanceCreateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    result: *mut vk::Instance,
) -> vk::Result {
    // SAFETY: This is called by the loader with a valid instance creation chain.
    let Some(link) = (unsafe { loader::advance((*info).p_next) }) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let get = link.instance;
    // SAFETY: Vulkan binds each name to the corresponding PFN type, including the
    // optional KHR aliases, which have identical signatures to their core versions.
    unsafe {
        let Some(raw) = get(vk::Instance::null(), c"vkCreateInstance".as_ptr()) else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let start: vk::PFN_vkCreateInstance = transmute(raw);
        let status = start(info, allocator, result);
        if status != vk::Result::SUCCESS {
            return status;
        }
        let instance = *result;
        let lookup = |s: &CStr| get(instance, s.as_ptr());
        let Some(stop) = lookup(c"vkDestroyInstance") else {
            return vk::Result::ERROR_INITIALIZATION_FAILED;
        };
        let mut next = Instance {
            handle: instance,
            lookup: get,
            physical: link.other,
            destroy: transmute::<unsafe extern "system" fn(), vk::PFN_vkDestroyInstance>(stop),
            memory: None,
            memory_khr: None,
            properties: None,
            reserve: spill::Reserve::parse(std::env::var(spill::Reserve::VARIABLE).ok().as_deref()),
            learned: Mutex::new(spill::Learned::default()),
            devices: Mutex::new(BTreeMap::new()),
        };
        if graphics(&*info) {
            next.properties = transmute::<Proc, Option<PropertiesQuery>>(
                lookup(c"vkGetPhysicalDeviceProperties2")
                    .or_else(|| lookup(c"vkGetPhysicalDeviceProperties2KHR")),
            );
            next.memory = transmute::<Proc, Option<MemoryQuery>>(lookup(
                c"vkGetPhysicalDeviceMemoryProperties2",
            ));
            next.memory_khr = transmute::<Proc, Option<MemoryQuery>>(lookup(
                c"vkGetPhysicalDeviceMemoryProperties2KHR",
            ));
        }
        let key = loader::key(instance);
        INSTANCES
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, Arc::new(next));
        status
    }
}

unsafe extern "system" fn destroy(
    instance: vk::Instance,
    allocator: *const vk::AllocationCallbacks<'_>,
) {
    if instance.is_null() {
        return;
    }
    // SAFETY: The instance stays alive until its next vkDestroyInstance returns.
    let key = unsafe { loader::key(instance) };
    let next = INSTANCES
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    if let Some(next) = next {
        unsafe { (next.destroy)(instance, allocator) };
    }
}

impl Instance {
    /// Resolve the actual DRM card once per physical device in this instance.
    unsafe fn display(&self, physical: vk::PhysicalDevice) -> bool {
        let Some(properties) = self.properties else {
            return false;
        };
        let devices = || self.devices.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&active) = devices().get(&physical.as_raw()) {
            return active;
        }
        // The DRM properties start empty. If the driver does not fill them we skip the device.
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
        // SAFETY: Use the next layer with its own physical device and our local output chain.
        unsafe { properties(physical, &mut props) };
        let active = display::drives_screen(Path::new("/sys/dev/char"), &props.properties, &drm);
        // A connector can change while two threads perform the first lookup.
        // Publish one layout and keep it stable until the instance is destroyed.
        *devices().entry(physical.as_raw()).or_insert(active)
    }
}

unsafe extern "system" fn legacy(
    p: vk::PhysicalDevice,
    out: *mut vk::PhysicalDeviceMemoryProperties,
) {
    // SAFETY: The caller provides a live physical device and writable properties.
    // The loader's legacy entry point has the signature below on every Vulkan version.
    unsafe {
        let Some(next) = instance_for(loader::key(p)) else {
            return;
        };
        let Some(raw) = (next.lookup)(next.handle, c"vkGetPhysicalDeviceMemoryProperties".as_ptr())
        else {
            return;
        };
        let get: vk::PFN_vkGetPhysicalDeviceMemoryProperties = transmute(raw);
        get(p, out);
        if next.display(p) {
            spill::Heaps::expose(&mut *out);
        }
    }
}

unsafe extern "system" fn memory(
    p: vk::PhysicalDevice,
    out: *mut vk::PhysicalDeviceMemoryProperties2<'_>,
) {
    // SAFETY: Forward the original arguments through the core entry point.
    unsafe { query(p, out, |i| i.memory) }
}

unsafe extern "system" fn memory_khr(
    p: vk::PhysicalDevice,
    out: *mut vk::PhysicalDeviceMemoryProperties2<'_>,
) {
    // SAFETY: Forward the original arguments through the KHR entry point.
    unsafe { query(p, out, |i| i.memory_khr) }
}

unsafe fn query(
    p: vk::PhysicalDevice,
    out: *mut vk::PhysicalDeviceMemoryProperties2<'_>,
    function: impl Fn(&Instance) -> Option<MemoryQuery>,
) {
    // SAFETY: p belongs to the calling instance. Preserve every pNext output.
    // On a display GPU with the extra choice, only the local budget changes.
    // Devices read the driver's own budget through the next layer instead.
    unsafe {
        let Some(next) = instance_for(loader::key(p)) else {
            return;
        };
        let Some(call) = function(&next) else { return };
        call(p, out);
        if !next.display(p) {
            return;
        }
        if let Some(heaps) = spill::Heaps::new(&(*out).memory_properties)
            && let Some(budget) = spill::budget_in((*out).p_next)
        {
            // With the default reserve, also hold back what this client has
            // been found to use beyond its budget. A reserve given by the
            // user is taken as it is.
            let extra = match (next.reserve, next.learned.lock()) {
                (spill::Reserve::Automatic, Ok(mut learned)) => {
                    let excess = heaps.excess(&*budget, next.reserve);
                    learned.observe(Instant::now(), excess, heaps.learned_cap());
                    learned.extra()
                }
                _ => 0,
            };
            heaps.report(&mut *budget, next.reserve, extra);
        }
        spill::Heaps::expose(&mut (*out).memory_properties);
    }
}
