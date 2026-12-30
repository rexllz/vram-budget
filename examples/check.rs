//! Compare Vulkan memory types, heap sizes and live budgets without allocating any VRAM.
use ash::{Entry, Instance, khr, vk};
use std::{ffi::CStr, process::ExitCode};

#[cfg(not(test))]
#[path = "../src/pressure.rs"]
mod pressure;
// The layer's own arithmetic, so the expected budget cannot drift from it.
#[allow(dead_code)]
#[path = "../src/spill.rs"]
mod spill;

// Live budgets move between two queries. Other programs allocate meanwhile.
const DRIFT: u64 = 128 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layout {
    id: (u32, u32),
    types: Vec<(u32, u32)>,
    heaps: Vec<(u64, u32)>,
}

impl Layout {
    fn read(
        device: &vk::PhysicalDeviceProperties,
        memory: &vk::PhysicalDeviceMemoryProperties,
    ) -> Self {
        Self {
            id: (device.vendor_id, device.device_id),
            types: memory
                .memory_types_as_slice()
                .iter()
                .map(|t| (t.heap_index, t.property_flags.as_raw()))
                .collect(),
            heaps: memory
                .memory_heaps_as_slice()
                .iter()
                .map(|h| (h.size, h.flags.as_raw()))
                .collect(),
        }
    }

    // The layer can add a duplicate of a single device-local type. Every
    // other type and every heap must keep its original order and properties.
    fn adds_choice_to(&self, base: &Self) -> bool {
        self.id == base.id
            && self.heaps == base.heaps
            && self.types.len() == base.types.len() + 1
            && base.types.iter().enumerate().any(|(i, t)| {
                t.1 == vk::MemoryPropertyFlags::DEVICE_LOCAL.as_raw()
                    && self.types[..=i] == base.types[..=i]
                    && self.types[i + 1..] == base.types[i..]
            })
    }
}

fn instance(entry: &Entry, graphics: bool) -> Result<Instance, vk::Result> {
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
    let mut extensions = vec![khr::get_physical_device_properties2::NAME.as_ptr()];
    if graphics {
        extensions.push(khr::surface::NAME.as_ptr());
    }
    let create = vk::InstanceCreateInfo::default()
        .application_info(&app)
        .enabled_extension_names(&extensions);
    // SAFETY: The application info and extension array live through the call.
    unsafe { entry.create_instance(&create, None) }
}

/// One GPU as one kind of instance sees it. The budget is that of the local
/// heap the layer would act on, when the layout has one.
struct Gpu {
    layout: Layout,
    heaps: Option<spill::Heaps>,
    budget: Option<u64>,
}

fn show(entry: &Entry, instance: &Instance, kind: &str) -> Result<Vec<Gpu>, vk::Result> {
    let khr = khr::get_physical_device_properties2::Instance::new(entry, instance);
    let mut result = Vec::new();
    // SAFETY: All handles come from this instance, the extension is checked
    // before querying it and both output structures have the correct sType.
    unsafe {
        for gpu in instance.enumerate_physical_devices()? {
            let extensions = instance.enumerate_device_extension_properties(gpu)?;
            if !extensions
                .iter()
                .any(|ext| ext.extension_name_as_c_str() == Ok(vk::EXT_MEMORY_BUDGET_NAME))
            {
                continue;
            }
            let device = instance.get_physical_device_properties(gpu);
            let name = CStr::from_ptr(device.device_name.as_ptr()).to_string_lossy();
            let legacy = instance.get_physical_device_memory_properties(gpu);
            let mut core = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
            let mut alias = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
            let mut properties =
                vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut core);
            instance.get_physical_device_memory_properties2(gpu, &mut properties);
            let memory = properties.memory_properties;
            let mut properties =
                vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut alias);
            khr.get_physical_device_memory_properties2(gpu, &mut properties);
            let layout = Layout::read(&device, &memory);
            for other in [legacy, properties.memory_properties] {
                assert_eq!(
                    layout,
                    Layout::read(&device, &other),
                    "Mismatched Vulkan queries"
                );
            }
            let heaps = spill::Heaps::new(&memory);
            result.push(Gpu {
                layout,
                heaps,
                budget: heaps.map(|h| core.heap_budget[h.local_heap()]),
            });
            println!(
                "{name} | {kind} | {} memory types | legacy, core and KHR agree",
                memory.memory_type_count
            );
            for (i, heap) in memory.memory_heaps_as_slice().iter().enumerate() {
                let pool = if heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) {
                    "local"
                } else {
                    "system"
                };
                println!(
                    "  {pool} heap {i} | {} MiB total | {} MiB core budget | {} MiB KHR budget",
                    heap.size >> 20,
                    core.heap_budget[i] >> 20,
                    alias.heap_budget[i] >> 20
                );
            }
        }
    }
    Ok(result)
}

fn probe() -> Result<(Vec<Gpu>, Vec<Gpu>), vk::Result> {
    let entry = Entry::linked();
    // Keep both instances alive to catch accidental sharing of their dispatch tables.
    let compute = instance(&entry, false)?;
    let graphics = instance(&entry, true);
    let result = graphics.as_ref().map_err(|e| *e).and_then(|graphics| {
        Ok((
            show(&entry, &compute, "compute")?,
            show(&entry, graphics, "graphics")?,
        ))
    });
    // SAFETY: These instances have no live child objects or active callers.
    unsafe {
        if let Ok(graphics) = graphics {
            graphics.destroy_instance(None);
        }
        compute.destroy_instance(None);
    }
    result
}

fn layouts(gpus: &[Gpu]) -> Vec<&Layout> {
    gpus.iter().map(|g| &g.layout).collect()
}

/// Pair every graphics GPU with its compute twin, in graphics order. The flag
/// marks a GPU where graphics instances see the extra choice.
fn compare(compute: &[&Layout], graphics: &[&Layout]) -> Result<Vec<(usize, bool)>, &'static str> {
    if compute.is_empty() || compute.len() != graphics.len() {
        return Err("No matching set of GPUs supporting VK_EXT_memory_budget.");
    }
    let mut taken = vec![false; compute.len()];
    let mut pairs = Vec::new();
    for gpu in graphics {
        let free =
            |f: &dyn Fn(&Layout) -> bool| (0..compute.len()).find(|&i| !taken[i] && f(compute[i]));
        let (index, active) = if let Some(i) = free(&|c| c == *gpu) {
            (i, false)
        } else if let Some(i) = free(&|c| gpu.adds_choice_to(c)) {
            (i, true)
        } else {
            return Err("Unexpected difference between compute and graphics memory layouts.");
        };
        taken[index] = true;
        pairs.push((index, active));
    }
    Ok(pairs)
}

/// A graphics client is told less than the driver offers only where the extra
/// choice exists. Everywhere else the two kinds of instance must agree.
fn budgets(
    compute: &[Gpu],
    graphics: &[Gpu],
    pairs: &[(usize, bool)],
    reserve: spill::Reserve,
) -> Result<(), &'static str> {
    for (seen, &(twin, active)) in graphics.iter().zip(pairs) {
        let native = &compute[twin];
        let (Some(heaps), Some(driver), Some(told)) = (native.heaps, native.budget, seen.budget)
        else {
            continue;
        };
        let expected = if active {
            heaps.offered(driver, reserve)
        } else {
            driver
        };
        println!(
            "Local budget | driver {} MiB | graphics clients are told {} MiB | expected {} MiB",
            driver >> 20,
            told >> 20,
            expected >> 20
        );
        if told.abs_diff(expected) > DRIFT {
            return Err("Unexpected local budget. Run again on a quiet desktop before concluding.");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let expect = match &args[..] {
        [] => None,
        [s] if s == "--expect-active" => Some(true),
        [s] if s == "--expect-inactive" => Some(false),
        _ => {
            eprintln!("Usage: check [--expect-active | --expect-inactive]");
            return ExitCode::from(2);
        }
    };
    #[cfg(not(test))]
    match pressure::allowance() {
        Some(bytes) => println!(
            "Host allowance before Vulkan budget checks: {} MiB",
            bytes >> 20
        ),
        None => println!("Host checks unavailable. Voluntary system allocations are paused."),
    }
    let reserve = spill::Reserve::parse(std::env::var(spill::Reserve::VARIABLE).ok().as_deref());
    let result = probe()
        .map_err(|e| format!("Vulkan query failed: {e:?}"))
        .and_then(|(compute, graphics)| {
            let pairs = compare(&layouts(&compute), &layouts(&graphics))?;
            budgets(&compute, &graphics, &pairs, reserve)?;
            Ok(pairs.iter().filter(|(_, active)| *active).count())
        });
    let active = match result {
        Ok(count) => count,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    println!("GPUs exposing the extra graphics memory type: {active}");
    if expect.is_some_and(|expected| expected != (active != 0)) {
        eprintln!("Unexpected layer state. Check the session, loader and display connection.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(types: &[u32]) -> Layout {
        Layout {
            id: (7, 11),
            types: types.iter().map(|&flags| (0, flags)).collect(),
            heaps: vec![(8192, 1)],
        }
    }

    #[test]
    fn detect_only_one_new_local_choice_with_unchanged_heaps() {
        let base = gpu(&[0, 1, 3]);
        let extended = gpu(&[0, 1, 1, 3]);
        assert_eq!(compare(&[&base], &[&base]), Ok(vec![(0, false)]));
        assert_eq!(compare(&[&base], &[&extended]), Ok(vec![(0, true)]));
        assert!(compare(&[&base], &[&gpu(&[0, 1, 3, 3])]).is_err());
        let mut altered = extended.clone();
        altered.heaps[0].0 /= 2;
        assert!(compare(&[&base], &[&altered]).is_err());
        assert!(compare(&[], &[]).is_err());
        // Two identical cards pair one to one instead of both taking the first.
        assert_eq!(
            compare(&[&base, &base], &[&extended, &base]),
            Ok(vec![(0, true), (1, false)])
        );
    }

    #[test]
    fn gpu_order_can_change_between_instances() {
        let mut other = gpu(&[3]);
        other.id.1 += 1;
        assert_eq!(
            compare(&[&gpu(&[1]), &other], &[&other, &gpu(&[1, 1])]),
            Ok(vec![(1, false), (0, true)])
        );
    }

    // An 8 GiB local heap, so the layer's margin is 512 MiB and it holds back 1 GiB.
    fn seen(budget_mib: u64) -> Gpu {
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 2,
            memory_heap_count: 2,
            ..Default::default()
        };
        memory.memory_heaps[0].size = 32 << 30;
        memory.memory_heaps[1] = vk::MemoryHeap::default()
            .flags(vk::MemoryHeapFlags::DEVICE_LOCAL)
            .size(8 << 30);
        memory.memory_types[1] = vk::MemoryType::default()
            .heap_index(1)
            .property_flags(vk::MemoryPropertyFlags::DEVICE_LOCAL);
        Gpu {
            layout: gpu(&[1]),
            heaps: spill::Heaps::new(&memory),
            budget: Some(budget_mib << 20),
        }
    }

    #[test]
    fn only_a_gpu_with_the_extra_choice_is_told_a_lower_budget() {
        use spill::Reserve::{Automatic, Bytes};
        let check = |told, active, reserve| {
            budgets(&[seen(6000)], &[seen(told)], &[(0, active)], reserve).is_ok()
        };
        assert!(check(3952, true, Automatic));
        assert!(check(3952 + 100, true, Automatic));
        assert!(!check(6000, true, Automatic));
        assert!(check(6000, true, Bytes(0)));
        assert!(check(5700, true, Bytes(300 << 20)));
        assert!(check(6000, false, Automatic));
        assert!(!check(3952, false, Automatic));
        let mut unknown = seen(1);
        unknown.budget = None;
        assert!(budgets(&[seen(6000)], &[unknown], &[(0, true)], Automatic).is_ok());
    }
}
