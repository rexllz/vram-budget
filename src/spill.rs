//! Split one local memory type into two adjacent choices without adding a heap.
//! The first can use either backing store. The second always uses native VRAM.
//! The intersection rule is what makes this safe for suballocation and aliasing.
use ash::vk;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct Heaps {
    local: u32,
    system: u32,
    local_heap: usize,
    local_types: u32,
    system_heap: usize,
    margin: u64,
}

/// How much less than the driver's budget a graphics client is told it has
/// on the display GPU. A client that sizes its pools from the budget then
/// stops short of the margin instead of having later requests moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reserve {
    /// Four times the margin: twice to stay free, so that a client at the
    /// target is still a full margin away from the point where placement
    /// starts to change, and twice for what a client holds beyond the budget
    /// it is told. The second part is there from the first query, because
    /// the time an engine spends loading is when it overshoots the most.
    Automatic,
    Bytes(u64),
}

/// What one client uses beyond the budget it is told, learned while it runs.
///
/// Some engines size their pools from the budget and still end up above it,
/// by a steady amount: their own accounting misses part of what the process
/// allocates. A fixed reserve is then too small for them and wasteful for a
/// client that keeps to its budget. So the layer watches the distance between
/// the client's usage and the budget the default reserve aims for, and lowers
/// the reported budget by what stays above it.
///
/// Only the smallest excess of a whole settling period counts, so a peak
/// during loading or the moments before an engine has trimmed its pools do
/// not. The extra never shrinks during the life of the client, which keeps a
/// streaming engine from loading and dropping textures in turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Learned {
    extra: u64,
    window: Option<(Instant, u64)>,
}

impl Learned {
    /// Long enough for an engine to trim its pools after a lower budget.
    pub const SETTLE: Duration = Duration::from_secs(30);
    /// An excess below this is noise between two readings, not a habit.
    pub const DEADBAND: u64 = 64 << 20;

    pub fn extra(self) -> u64 {
        self.extra
    }

    /// Take one reading of the excess over the target.
    pub fn observe(&mut self, now: Instant, excess: u64, cap: u64) {
        let (start, least) = match self.window {
            Some((start, least)) => (start, least.min(excess)),
            None => (now, excess),
        };
        if now.saturating_duration_since(start) < Self::SETTLE {
            self.window = Some((start, least));
            return;
        }
        if least >= Self::DEADBAND {
            self.extra = self.extra.saturating_add(least).min(cap);
        }
        self.window = None;
    }
}

impl Reserve {
    /// The override is a whole number of MiB. Zero reports the driver's
    /// budget unchanged. Anything else that is not a number is ignored.
    pub const VARIABLE: &str = "VRAM_BUDGET_RESERVE_MIB";

    pub fn parse(value: Option<&str>) -> Self {
        match value.and_then(|v| v.trim().parse::<u64>().ok()) {
            Some(mib) => Self::Bytes(mib.saturating_mul(1 << 20)),
            None => Self::Automatic,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    NativeOnly,
    NativeFirst(u32),
    SystemFirst(u32),
}

impl Placement {
    // Keep retries bounded. A driver can reject a local request before the
    // reported budget reflects other clients' allocations. Never retry a
    // device loss, a host OOM on the native path or an unfamiliar status.
    pub fn allocate<R>(
        self,
        native: u32,
        reserve_host: impl FnOnce() -> Option<R>,
        mut attempt: impl FnMut(u32) -> vk::Result,
    ) -> vk::Result {
        match self {
            Self::NativeOnly => attempt(native),
            Self::NativeFirst(system) => {
                let status = attempt(native);
                if status == vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                    && let Some(_reservation) = reserve_host()
                {
                    return attempt(system);
                }
                status
            }
            Self::SystemFirst(system) => {
                if let Some(_reservation) = reserve_host() {
                    let status = attempt(system);
                    if !matches!(
                        status,
                        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                            | vk::Result::ERROR_OUT_OF_HOST_MEMORY
                    ) {
                        return status;
                    }
                }
                attempt(native)
            }
        }
    }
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
        let local_types = types
            .iter()
            .enumerate()
            .filter(|(_, ty)| ty.heap_index as usize == local_heap)
            .fold(0u32, |bits, (i, _)| bits | (1 << i));
        Some(Self {
            local: local as u32,
            system: system as u32,
            local_heap,
            local_types,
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

    pub fn on_local_heap(self, index: u32) -> bool {
        self.local_types & 1u32.checked_shl(self.native(index)).unwrap_or(0) != 0
    }

    pub fn local_heap(self) -> usize {
        self.local_heap
    }

    // An override larger than the budget must not tell a client that it has
    // nothing. Half of the driver's figure is the least a client ever sees.
    pub fn offered(self, native: u64, reserve: Reserve) -> u64 {
        let held_back = match reserve {
            Reserve::Automatic => self.margin * 4,
            Reserve::Bytes(bytes) => bytes,
        };
        native.saturating_sub(held_back).max(native / 2)
    }

    /// Lower only the local heap's budget. Heap sizes, usage and the other
    /// heaps keep the driver's values, and so does this layer's own reading.
    ///
    /// `extra` is what this client has been found to use beyond its reported
    /// budget, see `Learned`. The floor of half the driver's figure holds.
    pub fn report(
        self,
        b: &mut vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>,
        reserve: Reserve,
        extra: u64,
    ) {
        let budget = &mut b.heap_budget[self.local_heap()];
        let native = *budget;
        *budget = self
            .offered(native, reserve)
            .saturating_sub(extra)
            .max(native / 2);
    }

    /// How far the client's local usage is above the target, which leaves
    /// twice the margin of the driver's budget free. Zero for a client that
    /// overshoots its reported budget by no more than the default allows for.
    pub fn excess(
        self,
        b: &vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>,
        reserve: Reserve,
    ) -> u64 {
        let native = b.heap_budget[self.local_heap];
        if native == 0 {
            return 0;
        }
        let _ = reserve;
        b.heap_usage[self.local_heap].saturating_sub(native.saturating_sub(self.margin * 2))
    }

    /// The most that `Learned` may add to the reserve: an eighth of the heap,
    /// at most 2 GiB.
    pub fn learned_cap(self) -> u64 {
        self.margin * 2
    }

    pub fn placement(
        self,
        b: &vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>,
        size: u64,
        in_flight: u64,
    ) -> Placement {
        let free = |i: usize| b.heap_budget[i].saturating_sub(b.heap_usage[i]);
        if b.heap_budget[self.local_heap] == 0
            || free(self.system_heap).saturating_sub(size) <= self.margin * 2
        {
            return Placement::NativeOnly;
        }
        let left = free(self.local_heap)
            .saturating_sub(in_flight)
            .saturating_sub(size);
        if left < self.margin {
            Placement::SystemFirst(self.system)
        } else {
            Placement::NativeFirst(self.system)
        }
    }
}

/// Find the budget output in a memory properties query, if the client asked for it.
/// The caller must supply the valid pNext chain of that query's output structure.
pub unsafe fn budget_in(
    mut node: *mut std::ffi::c_void,
) -> Option<*mut vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'static>> {
    // SAFETY: For valid Vulkan outputs the sType tag specifies each structure's layout.
    unsafe {
        while !node.is_null() {
            let base = node.cast::<vk::BaseOutStructure<'_>>();
            if (*base).s_type == vk::StructureType::PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT {
                return Some(node.cast());
            }
            node = (*base).p_next.cast();
        }
    }
    None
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
    use Placement::{NativeFirst, NativeOnly, SystemFirst};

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
        assert_eq!(h.placement(&b, 16 * MIB, 0), NativeFirst(0));
        b.heap_usage[1] = b.heap_budget[1] - 520 * MIB;
        assert_eq!(h.placement(&b, 8 * MIB, 0), NativeFirst(0));
        assert_eq!(h.placement(&b, 8 * MIB, MIB), SystemFirst(0));
        assert_eq!(h.placement(&b, 16 * MIB, 0), SystemFirst(0));
        b.heap_usage[1] = u64::MAX;
        assert_eq!(h.placement(&b, 16 * MIB, 0), SystemFirst(0));
        b.heap_usage[0] = b.heap_budget[0] - 1024 * MIB;
        assert_eq!(h.placement(&b, 16 * MIB, 0), NativeOnly);
        b.heap_usage[0] = 0;
        b.heap_budget[1] = 0;
        assert_eq!(h.placement(&b, 16 * MIB, 0), NativeOnly);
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
            assert_eq!(h.placement(&b, incoming, 0), NativeFirst(0));
            assert_eq!(h.placement(&b, incoming + 1, 0), SystemFirst(0));
            b.heap_usage[0] = b.heap_budget[0] - margin * MIB * 2 - incoming - 1;
            assert_eq!(h.placement(&b, incoming + 1, 0), NativeOnly);
            b.heap_usage[0] = 0;
        }
    }

    #[test]
    fn a_client_is_told_less_than_the_driver_offers_on_the_local_heap_only() {
        let h = Heaps::new(&layout()).unwrap();
        assert_eq!(h.local_heap(), 1);
        let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        b.heap_budget[0] = 20 << 30;
        b.heap_budget[1] = 6 << 30;
        b.heap_usage[1] = 5 << 30;
        let native = b;
        // An 8 GiB heap has a 512 MiB margin, so 2 GiB is held back.
        h.report(&mut b, Reserve::Automatic, 0);
        assert_eq!(b.heap_budget[1], 4 << 30);
        assert_eq!(b.heap_budget[0], native.heap_budget[0]);
        assert_eq!(b.heap_usage, native.heap_usage);
        b = native;
        h.report(&mut b, Reserve::Bytes(0), 0);
        assert_eq!(b.heap_budget, native.heap_budget);
        h.report(&mut b, Reserve::Bytes(300 * MIB), 0);
        assert_eq!(b.heap_budget[1], (6 << 30) - 300 * MIB);
        b = native;
        h.report(&mut b, Reserve::Bytes(u64::MAX), 0);
        assert_eq!(b.heap_budget[1], 3 << 30);
        b.heap_budget[1] = 0;
        h.report(&mut b, Reserve::Automatic, 0);
        assert_eq!(b.heap_budget[1], 0);
    }

    #[test]
    fn a_client_at_the_target_is_a_full_margin_from_a_changed_placement() {
        let mut m = layout();
        for size in [4u64, 8, 12, 16, 32] {
            m.memory_heaps[1].size = size << 30;
            let h = Heaps::new(&m).unwrap();
            let margin = (m.memory_heaps[1].size / 16).min(1 << 30);
            let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
            b.heap_budget[0] = 64 << 30;
            b.heap_budget[1] = m.memory_heaps[1].size * 3 / 4;
            let told = h.offered(b.heap_budget[1], Reserve::Automatic);
            assert_eq!(b.heap_budget[1] - told, margin * 4);
            // The default allows for a client that holds twice the margin
            // more than it is told.
            b.heap_usage[1] = told + margin * 2;
            assert_eq!(h.excess(&b, Reserve::Automatic), 0);
            assert_eq!(h.placement(&b, margin, 0), NativeFirst(0));
            assert_eq!(h.placement(&b, margin + 1, 0), SystemFirst(0));
        }
    }

    /// A client that always ends up `habit` above whatever it is told.
    fn run(h: Heaps, native: u64, habit: u64, seconds: u64, trims: bool) -> (Learned, u64) {
        let start = Instant::now();
        let mut learned = Learned::default();
        let mut b = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut told = h.offered(native, Reserve::Automatic);
        let first = told;
        for second in 0..=seconds {
            b.heap_budget[1] = native;
            b.heap_usage[1] = if trims { told } else { first } + habit;
            let excess = h.excess(&b, Reserve::Automatic);
            learned.observe(start + Duration::from_secs(second), excess, h.learned_cap());
            h.report(&mut b, Reserve::Automatic, learned.extra());
            told = b.heap_budget[1];
        }
        (learned, told)
    }

    #[test]
    fn a_client_that_overshoots_by_a_steady_amount_is_told_that_much_less() {
        let mut m = layout();
        m.memory_heaps[1].size = 12 << 30;
        let h = Heaps::new(&m).unwrap();
        let native = 9 << 30;
        let base = h.offered(native, Reserve::Automatic);

        // Nothing changes before a full settling period has passed.
        // The default allows for 1536 MiB here, so 864 MiB of the habit is left.
        let (learned, told) = run(h, native, 2400 * MIB, Learned::SETTLE.as_secs() - 1, true);
        assert_eq!((learned.extra(), told), (0, base));

        // Then the rest is learned once, and it stays: the usage is back at
        // the target, so there is nothing more to add.
        for seconds in [30, 300, 3000] {
            let (learned, told) = run(h, native, 2400 * MIB, seconds, true);
            assert_eq!(
                (learned.extra(), told),
                (864 * MIB, base - 864 * MIB),
                "{seconds} s"
            );
        }

        // A client that keeps to its budget, or is above it by what the
        // default allows for, or by less than the deadband more, keeps the
        // default.
        for habit in [0, 1536 * MIB, 1536 * MIB + Learned::DEADBAND - 1] {
            let (learned, told) = run(h, native, habit, 300, true);
            assert_eq!((learned.extra(), told), (0, base), "{habit}");
        }
    }

    #[test]
    fn a_client_that_ignores_the_budget_stops_at_the_cap_and_the_floor() {
        let mut m = layout();
        m.memory_heaps[1].size = 12 << 30;
        let h = Heaps::new(&m).unwrap();
        assert_eq!(h.learned_cap(), 1536 * MIB);
        let (learned, told) = run(h, 9 << 30, 3 << 30, 3000, false);
        assert_eq!(learned.extra(), 1536 * MIB);
        assert_eq!(told, (9u64 << 30) / 2);
    }

    #[test]
    fn a_peak_inside_a_settling_period_is_not_a_habit() {
        let start = Instant::now();
        let mut learned = Learned::default();
        let cap = 3 << 30;
        // High while loading, back in budget before the period ends.
        for (second, excess) in [(0, 2000 * MIB), (10, 900 * MIB), (20, 0), (30, 700 * MIB)] {
            learned.observe(start + Duration::from_secs(second), excess, cap);
        }
        assert_eq!(learned.extra(), 0);
        // The next period starts with the next reading and takes its smallest.
        for (second, excess) in [(31, 700 * MIB), (45, 500 * MIB), (61, 800 * MIB)] {
            learned.observe(start + Duration::from_secs(second), excess, cap);
        }
        assert_eq!(learned.extra(), 500 * MIB);
        // A clock that steps back does not end a period early.
        learned.observe(start, 4000 * MIB, cap);
        assert_eq!(learned.extra(), 500 * MIB);
    }

    #[test]
    fn the_override_is_whole_mib_and_anything_else_keeps_the_default() {
        assert_eq!(Reserve::parse(None), Reserve::Automatic);
        assert_eq!(Reserve::parse(Some("0")), Reserve::Bytes(0));
        assert_eq!(Reserve::parse(Some(" 1536\n")), Reserve::Bytes(1536 * MIB));
        for junk in ["", "-1", "1.5", "1G", "native"] {
            assert_eq!(Reserve::parse(Some(junk)), Reserve::Automatic);
        }
        assert_eq!(
            Reserve::parse(Some(&u64::MAX.to_string())),
            Reserve::Bytes(u64::MAX)
        );
    }

    #[test]
    fn find_the_budget_output_anywhere_in_the_query_chain() {
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut other = vk::PhysicalDeviceMemoryBudgetPropertiesEXT {
            s_type: vk::StructureType::from_raw(i32::MAX),
            ..Default::default()
        };
        let expected: *mut vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_> = &mut budget;
        // SAFETY: Each chain is built from live structures that start with sType and pNext.
        unsafe {
            assert!(budget_in(std::ptr::null_mut()).is_none());
            let mut plain = vk::PhysicalDeviceMemoryProperties2::default();
            assert!(budget_in(plain.p_next).is_none());
            plain = plain.push_next(&mut other);
            assert!(budget_in(plain.p_next).is_none());
            let query = vk::PhysicalDeviceMemoryProperties2::default()
                .push_next(&mut budget)
                .push_next(&mut other);
            assert_eq!(budget_in(query.p_next).map(|b| b.cast()), Some(expected));
        }
    }

    #[test]
    fn account_for_all_aliases_of_the_local_heap() {
        let h = Heaps::new(&layout()).unwrap();
        for i in 0..5 {
            assert_eq!(h.on_local_heap(i), i >= 2);
        }
        assert!(!h.on_local_heap(u32::MAX));
    }

    #[test]
    fn never_retry_a_fatal_error_or_retry_more_than_once() {
        use vk::Result as R;
        let only_native = || -> Option<()> { panic!("No host read expected") };
        for status in [R::ERROR_DEVICE_LOST, R::ERROR_UNKNOWN, R::SUCCESS] {
            let mut attempts = Vec::new();
            assert_eq!(
                NativeFirst(4).allocate(2, only_native, |i| {
                    attempts.push(i);
                    status
                }),
                status
            );
            assert_eq!(attempts, [2]);
            attempts.clear();
            assert_eq!(
                SystemFirst(4).allocate(
                    2,
                    || Some(()),
                    |i| {
                        attempts.push(i);
                        status
                    }
                ),
                status
            );
            assert_eq!(attempts, [4]);
        }
        assert_eq!(
            NativeFirst(4).allocate(2, only_native, |_| R::ERROR_OUT_OF_HOST_MEMORY),
            R::ERROR_OUT_OF_HOST_MEMORY
        );
        for (plan, expected) in [(NativeFirst(4), [2, 4]), (SystemFirst(4), [4, 2])] {
            for second in [
                R::SUCCESS,
                R::ERROR_OUT_OF_DEVICE_MEMORY,
                R::ERROR_DEVICE_LOST,
            ] {
                let mut attempts = Vec::new();
                let result = plan.allocate(
                    2,
                    || Some(()),
                    |i| {
                        attempts.push(i);
                        if attempts.len() == 1 {
                            R::ERROR_OUT_OF_DEVICE_MEMORY
                        } else {
                            second
                        }
                    },
                );
                assert_eq!(result, second);
                assert_eq!(attempts, expected);
            }
        }
    }

    #[test]
    fn keep_the_host_reservation_only_during_a_system_attempt() {
        use std::cell::Cell;
        struct Ticket<'a>(&'a Cell<bool>);
        impl Drop for Ticket<'_> {
            fn drop(&mut self) {
                assert!(self.0.replace(false));
            }
        }
        for plan in [NativeFirst(4), SystemFirst(4)] {
            let held = Cell::new(false);
            let mut tries = 0;
            let result = plan.allocate(
                2,
                || {
                    assert!(!held.replace(true));
                    Some(Ticket(&held))
                },
                |i| {
                    tries += 1;
                    assert_eq!(held.get(), i == 4);
                    match (tries, i) {
                        (1, 2) => vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
                        (1, 4) => vk::Result::ERROR_OUT_OF_HOST_MEMORY,
                        _ => vk::Result::SUCCESS,
                    }
                },
            );
            assert_eq!(result, vk::Result::SUCCESS);
            assert_eq!(tries, 2);
            assert!(!held.get());
        }
    }

    #[test]
    fn a_closed_host_gate_keeps_both_paths_native() {
        for plan in [NativeFirst(4), SystemFirst(4), NativeOnly] {
            let mut attempts = Vec::new();
            let r = plan.allocate(
                2,
                || None::<()>,
                |i| {
                    attempts.push(i);
                    vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                },
            );
            assert_eq!(r, vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
            assert_eq!(attempts, [2]);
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
