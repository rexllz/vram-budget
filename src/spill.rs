//! Split one local memory type into two adjacent choices without adding a heap.
//! The first can use either backing store. The second always uses native VRAM.
//! The intersection rule is what makes this safe for suballocation and aliasing.
use ash::vk;

#[derive(Clone, Copy)]
pub struct Heaps {
    local: u32,
    system: u32,
    local_heap: usize,
    system_heap: usize,
    margin: u64,
}

impl Heaps {
    pub fn new(mem: &vk::PhysicalDeviceMemoryProperties) -> Option<Self> {
        let types = mem.memory_types_as_slice();
        if types.len() >= vk::MAX_MEMORY_TYPES {
            return None;
        }
        let heaps = mem.memory_heaps_as_slice();
        let local = types.iter().position(|t| {
            t.property_flags == vk::MemoryPropertyFlags::DEVICE_LOCAL
                && heaps[t.heap_index as usize].flags == vk::MemoryHeapFlags::DEVICE_LOCAL
        })?;
        let system = types.iter().position(|t| {
            t.property_flags.is_empty() && heaps[t.heap_index as usize].flags.is_empty()
        })?;
        let local_heap = types[local].heap_index as usize;
        let system_heap = types[system].heap_index as usize;
        Some(Self {
            local: local as u32,
            system: system as u32,
            local_heap,
            system_heap,
            // Leave room for scanout, compositor copies and allocations that
            // cannot spill. Limit the cost on high-capacity cards.
            margin: (heaps[local_heap].size / 16).min(1 << 30),
        })
    }

    pub fn expose(mem: &mut vk::PhysicalDeviceMemoryProperties) {
        let Some(h) = Self::new(mem) else {
            return;
        };
        let start = h.local as usize;
        mem.memory_types
            .copy_within(start..mem.memory_type_count as usize, start + 1);
        mem.memory_type_count += 1;
    }
    // Offer the extra type only when the driver allowed BOTH of the real types.
    // A pool intersecting multiple requirements loses it if any resource needs VRAM.
    pub fn mask(self, raw: u32, ordinary: bool) -> u32 {
        let bit = 1u32 << self.local;
        let low = bit - 1;
        let original = (raw & low) | ((raw & !low) << 1);
        let both = bit | (1u32 << self.system);
        if ordinary && raw & both == both {
            original | bit
        } else {
            original
        }
    }
    pub fn native(self, index: u32) -> u32 {
        index - u32::from(index > self.local)
    }
    pub fn flexible(self, index: u32) -> bool {
        self.local == index
    }

    pub fn placement(
        self,
        b: &vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>,
        size: u64,
    ) -> Option<u32> {
        let free = |i: usize| b.heap_budget[i].saturating_sub(b.heap_usage[i]);
        (b.heap_budget[self.local_heap] != 0
            && free(self.local_heap).saturating_sub(size) < self.margin
            && free(self.system_heap).saturating_sub(size) > self.margin * 2)
            .then_some(self.system)
    }
}

/// Only known, private, normal- or low-priority allocation chains are candidates.
/// The caller must supply the valid pNext chain of a Vulkan allocation.
pub unsafe fn eligible(info: &vk::MemoryAllocateInfo<'_>) -> bool {
    // VK_MEMORY_ALLOCATE_ZERO_INITIALIZE_BIT_EXT postdates the ash bindings.
    const ZERO_INITIALIZE: u32 = 8;
    let mut normal = false;
    let mut node = info.p_next.cast::<vk::BaseInStructure<'_>>();
    // SAFETY: For valid Vulkan inputs the sType tag specifies each structure's layout.
    unsafe {
        while !node.is_null() {
            match (*node).s_type {
                vk::StructureType::MEMORY_DEDICATED_ALLOCATE_INFO => {}
                vk::StructureType::MEMORY_ALLOCATE_FLAGS_INFO => {
                    if (*node.cast::<vk::MemoryAllocateFlagsInfo<'_>>())
                        .flags
                        .as_raw()
                        & !ZERO_INITIALIZE
                        != 0
                    {
                        return false;
                    }
                }
                vk::StructureType::MEMORY_PRIORITY_ALLOCATE_INFO_EXT => {
                    normal =
                        (*node.cast::<vk::MemoryPriorityAllocateInfoEXT<'_>>()).priority <= 0.5;
                }
                _ => return false,
            }
            node = (*node).p_next;
        }
    }
    normal
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    // An unfamiliar layout with system memory in heap zero and local memory
    // in heap one. The positions of the memory types are independent of these.
    fn layout() -> vk::PhysicalDeviceMemoryProperties {
        let mut m = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 4,
            memory_heap_count: 2,
            ..Default::default()
        };
        m.memory_heaps[0].size = 32 << 30;
        m.memory_heaps[1] = vk::MemoryHeap::default()
            .flags(vk::MemoryHeapFlags::DEVICE_LOCAL)
            .size(8 << 30);
        m.memory_types[0] = vk::MemoryType::default().heap_index(0);
        let cpu = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        m.memory_types[1] = vk::MemoryType::default().heap_index(0).property_flags(cpu);
        m.memory_types[2] = vk::MemoryType::default()
            .heap_index(1)
            .property_flags(vk::MemoryPropertyFlags::DEVICE_LOCAL);
        m.memory_types[3] = vk::MemoryType::default()
            .heap_index(1)
            .property_flags(cpu | vk::MemoryPropertyFlags::DEVICE_LOCAL);
        m
    }

    #[test]
    fn every_original_type_survives_translation_and_keeps_its_flags() {
        let m = layout();
        let h = Heaps::new(&m).unwrap();
        let mut exposed = m;
        Heaps::expose(&mut exposed);
        assert_eq!(exposed.memory_type_count, m.memory_type_count + 1);
        assert_eq!(exposed.memory_heap_count, m.memory_heap_count);
        for (i, ty) in exposed.memory_types_as_slice().iter().enumerate() {
            let old = m.memory_types[h.native(i as u32) as usize];
            assert_eq!(ty.heap_index, old.heap_index);
            assert!(ty.property_flags == old.property_flags);
        }
        for mask in 0..(1u32 << m.memory_type_count) {
            let mut restored = 0;
            let native = h.mask(mask, false);
            let choices = h.mask(mask, true);
            for i in 0..exposed.memory_type_count {
                if choices & (1 << i) != 0 {
                    restored |= 1 << h.native(i);
                }
            }
            assert_eq!(restored, mask);
            assert_eq!(native.count_ones(), mask.count_ones());
            assert_eq!(choices != native, mask & 0b0101 == 0b0101);
            assert_eq!(native & (1 << h.local), 0);
        }
    }

    #[test]
    fn one_strict_resource_keeps_the_pool_on_vram() {
        let h = Heaps::new(&layout()).unwrap();
        let flexible = h.mask(0b0101, true);
        let strict = h.mask(0b0100, true);
        let buffer = h.mask(0b1111, true);
        assert!(h.flexible((flexible & buffer & !1).trailing_zeros()));
        let shared = flexible & buffer & strict;
        assert_eq!(shared.count_ones(), 1);
        assert!(!h.flexible(shared.trailing_zeros()));
        assert_eq!(h.native(shared.trailing_zeros()), 2);
        for a in 0..16 {
            for b in 0..16 {
                assert_eq!(h.mask(a, true) & h.mask(b, true), h.mask(a & b, true));
            }
        }
    }

    #[test]
    fn unsupported_layouts_are_unchanged() {
        let mut m = layout();
        m.memory_types[0] = m.memory_types[1];
        assert!(Heaps::new(&m).is_none());
        Heaps::expose(&mut m);
        assert_eq!(m.memory_type_count, 4);
        let mut m = layout();
        m.memory_types[2] = m.memory_types[3];
        assert!(Heaps::new(&m).is_none());
        let mut m = layout();
        m.memory_type_count = vk::MAX_MEMORY_TYPES as u32;
        assert!(Heaps::new(&m).is_none());
        m.memory_type_count -= 1;
        let h = Heaps::new(&m).unwrap();
        assert_eq!(h.mask(1 << 30, true), 1 << 31);
        assert_eq!(h.native(31), 30);
    }

    #[test]
    fn both_budgets_and_the_incoming_request_matter() {
        let h = Heaps::new(&layout()).unwrap();
        let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        b.heap_budget[0] = 20 << 30;
        b.heap_budget[1] = 6 << 30;
        assert_eq!(h.placement(&b, 16 * MIB), None);
        b.heap_usage[1] = b.heap_budget[1] - 520 * MIB;
        assert_eq!(h.placement(&b, 8 * MIB), None);
        assert_eq!(h.placement(&b, 16 * MIB), Some(0));
        b.heap_usage[1] = u64::MAX;
        assert_eq!(h.placement(&b, 16 * MIB), Some(0));
        b.heap_usage[0] = b.heap_budget[0] - 1024 * MIB;
        assert_eq!(h.placement(&b, 16 * MIB), None);
        b.heap_usage[0] = 0;
        b.heap_budget[1] = 0;
        assert_eq!(h.placement(&b, 16 * MIB), None);
    }

    #[test]
    fn the_reserve_is_a_strict_threshold_capped_at_one_gib() {
        let mut m = layout();
        let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        b.heap_budget[0] = 12 << 30;
        b.heap_budget[1] = 3 << 30;
        for (size, margin) in [(4, 256), (12, 768), (16, 1024), (32, 1024)] {
            m.memory_heaps[1].size = size << 30;
            let h = Heaps::new(&m).unwrap();
            let incoming = 48 * MIB;
            b.heap_usage[1] = b.heap_budget[1] - margin * MIB - incoming;
            assert_eq!(h.placement(&b, incoming), None);
            assert_eq!(h.placement(&b, incoming + 1), Some(0));
            b.heap_usage[0] = b.heap_budget[0] - margin * MIB * 2 - incoming - 1;
            assert_eq!(h.placement(&b, incoming + 1), None);
            b.heap_usage[0] = 0;
        }
    }

    #[test]
    fn untagged_high_priority_addressed_and_shared_allocations_stay_native() {
        // SAFETY: Each test builds the allocation chain from live structures.
        unsafe {
            let mut priority = vk::MemoryPriorityAllocateInfoEXT::default().priority(0.5);
            let mut flags = vk::MemoryAllocateFlagsInfo::default();
            let mut external = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
            assert!(!eligible(&vk::MemoryAllocateInfo::default()));
            assert!(eligible(
                &vk::MemoryAllocateInfo::default().push_next(&mut priority)
            ));
            assert!(!eligible(
                &vk::MemoryAllocateInfo::default()
                    .push_next(&mut priority)
                    .push_next(&mut external)
            ));
            let mut unknown = vk::MemoryAllocateFlagsInfo {
                s_type: vk::StructureType::from_raw(i32::MAX),
                ..Default::default()
            };
            assert!(!eligible(
                &vk::MemoryAllocateInfo::default()
                    .push_next(&mut unknown)
                    .push_next(&mut priority)
            ));
            flags.flags = vk::MemoryAllocateFlags::DEVICE_ADDRESS;
            assert!(!eligible(
                &vk::MemoryAllocateInfo::default()
                    .push_next(&mut priority)
                    .push_next(&mut flags)
            ));
            priority.priority = 0.8;
            assert!(!eligible(
                &vk::MemoryAllocateInfo::default().push_next(&mut priority)
            ));
        }
    }
}
