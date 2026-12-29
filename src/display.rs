//! Resolve the selected Vulkan physical device to a live DRM connector.
use ash::vk;
use std::{fs, path::Path};

// PCI vendor ID. The allocation failure we're working around is in NVIDIA's display driver.
const NVIDIA: u32 = 0x10de;

pub fn drives_screen(
    root: &Path,
    device: &vk::PhysicalDeviceProperties,
    drm: &vk::PhysicalDeviceDrmPropertiesEXT<'_>,
) -> bool {
    if device.vendor_id != NVIDIA
        || device.device_type != vk::PhysicalDeviceType::DISCRETE_GPU
        || drm.has_primary == 0
    {
        return false;
    }
    let card = root.join(format!("{}:{}", drm.primary_major, drm.primary_minor));
    fs::read_dir(card)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            fs::read_to_string(entry.path().join("enabled")).is_ok_and(|s| s.trim() == "enabled")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn match_the_primary_device_and_an_enabled_connector() {
        let root = std::env::temp_dir().join(format!("vram-budget-{}", std::process::id()));
        let connector = root.join("301:17/card17-new-output");
        fs::create_dir_all(&connector).unwrap();
        let mut device = vk::PhysicalDeviceProperties {
            device_type: vk::PhysicalDeviceType::DISCRETE_GPU,
            vendor_id: NVIDIA,
            ..Default::default()
        };
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default()
            .primary_major(301)
            .primary_minor(17)
            .has_primary(true);
        assert!(!drives_screen(&root, &device, &drm));
        fs::write(connector.join("enabled"), "disabled\n").unwrap();
        assert!(!drives_screen(&root, &device, &drm));
        fs::write(connector.join("enabled"), "enabled\n").unwrap();
        assert!(drives_screen(&root, &device, &drm));
        drm.primary_minor = 11;
        assert!(!drives_screen(&root, &device, &drm));
        drm.primary_minor = 17;
        drm.has_primary = 0;
        assert!(!drives_screen(&root, &device, &drm));
        drm.has_primary = 1;
        device.vendor_id = 0x1234;
        assert!(!drives_screen(&root, &device, &drm));
        device.vendor_id = NVIDIA;
        device.device_type = vk::PhysicalDeviceType::INTEGRATED_GPU;
        assert!(!drives_screen(&root, &device, &drm));
        fs::remove_dir_all(root).unwrap();
    }
}
