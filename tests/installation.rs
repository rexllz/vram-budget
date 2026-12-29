//! Exercise the real installer in a private XDG directory. No GPU is needed.
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::PathBuf,
    process::Command,
};

struct Staging(PathBuf);

impl Staging {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("vram-budget staging {}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn installer(&self) -> Command {
        let mut command = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh"));
        command
            .current_dir(&self.0)
            .env("XDG_DATA_HOME", &self.0)
            .env("CARGO_NET_OFFLINE", "true");
        command
    }

    fn run(&self, args: &[&str], success: bool) {
        let output = self.installer().args(args).output().unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "Installer {args:?} returned {output:?}"
        );
    }

    fn layers(&self) -> PathBuf {
        self.0.join("vulkan/implicit_layer.d")
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
#[ignore = "builds release libraries with the installer"]
fn install_update_and_remove() {
    let stage = Staging::new();
    let layers = stage.layers();
    fs::create_dir_all(&layers).unwrap();
    let keep = layers.join("something-else.json");
    fs::write(&keep, b"unrelated").unwrap();
    stage.run(&["--unknown"], false);
    stage.run(&["--uninstall"], true);
    stage.run(&[], true);
    let native = layers.join("libvram_budget.so");
    let original = fs::File::open(&native).unwrap();
    assert_eq!(&fs::read(&native).unwrap()[..5], b"\x7fELF\x02");
    assert_eq!(
        fs::read(layers.join("vram-budget.json")).unwrap(),
        include_bytes!("../vram-budget.json")
    );
    stage.run(&[], true);
    assert_ne!(
        original.metadata().unwrap().ino(),
        fs::metadata(&native).unwrap().ino()
    );
    if std::env::var_os("TEST_MULTILIB").is_some() {
        stage.run(&["--with-32"], true);
        assert_eq!(
            &fs::read(layers.join("libvram_budget32.so")).unwrap()[..5],
            b"\x7fELF\x01"
        );
        let manifest = fs::read_to_string(layers.join("vram-budget32.json")).unwrap();
        assert!(manifest.contains("VK_LAYER_LOCAL_vram_budget_32"));
        assert!(manifest.contains("./libvram_budget32.so"));
        let before = fs::metadata(&native).unwrap().ino();
        let failed = stage
            .installer()
            .env("CARGO_BUILD_TARGET", "i686-unknown-linux-gnu")
            .output()
            .unwrap();
        assert!(!failed.status.success());
        assert!(
            String::from_utf8_lossy(&failed.stderr).contains("Unexpected library architecture")
        );
        assert_eq!(fs::metadata(&native).unwrap().ino(), before);
    }
    stage.run(&["--uninstall"], true);
    stage.run(&["--uninstall"], true);
    assert_eq!(fs::read_dir(&layers).unwrap().count(), 1);
    assert_eq!(fs::read(&keep).unwrap(), b"unrelated");

    // A file with a matching name is insufficient evidence of ownership.
    symlink(&keep, &native).unwrap();
    stage.run(&[], false);
    stage.run(&["--uninstall"], false);
    assert!(native.is_symlink());
    fs::remove_file(&native).unwrap();
    fs::write(layers.join("vram-budget.json"), b"{}").unwrap();
    stage.run(&["--uninstall"], false);
    assert_eq!(fs::read(&keep).unwrap(), b"unrelated");
}
