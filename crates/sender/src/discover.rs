//! Finds a DS4's event nodes, lightbar and battery through `/sys/dev/char`, without `/sys/class`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::map::NodeKind;

/// Sony's USB vendor id and the DS4 product ids, both revisions and the wireless adapter.
const SONY: &str = "054c";
const DS4_PRODUCTS: [&str; 3] = ["05c4", "09cc", "0ba0"];

const EVDEV_MAJOR: &str = "13";
const PROP_POINTER: u64 = 1 << 0;
const PROP_BUTTONPAD: u64 = 1 << 2;
const PROP_ACCELEROMETER: u64 = 1 << 6;

/// Where sysfs and the event nodes live, so tests and containers can point elsewhere.
#[derive(Clone, Debug)]
pub struct Paths {
    pub sys: PathBuf,
    pub dev_input: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            sys: PathBuf::from("/sys"),
            dev_input: PathBuf::from("/dev/input"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeKind,
    /// The character device, such as `/dev/input/event5`.
    pub dev: PathBuf,
    /// The input device's sysfs directory, such as `.../input/input12`.
    pub sysfs: PathBuf,
    pub name: String,
}

/// One controller, with its nodes in `NodeKind` order and at most one of each kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ds4 {
    pub nodes: Vec<Node>,
    pub phys: String,
    /// The HID device above the input devices, which holds `leds` and `power_supply`.
    pub parent: PathBuf,
}

impl Ds4 {
    pub fn node(&self, kind: NodeKind) -> Option<&Node> {
        self.nodes.iter().find(|n| n.kind == kind)
    }

    /// The LED class lightbar, as hid-sony's three LEDs or hid-playstation's one multicolour LED.
    pub fn lightbar(&self) -> Option<Lightbar> {
        let mut leds: Vec<PathBuf> = fs::read_dir(self.parent.join("leds"))
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        leds.sort();
        for led in &leds {
            let Ok(index) = fs::read_to_string(led.join("multi_index")) else {
                continue;
            };
            let names: Vec<&str> = index.split_whitespace().collect();
            let pos = |c: &str| names.iter().position(|n| *n == c);
            if let (Some(r), Some(g), Some(b)) = (pos("red"), pos("green"), pos("blue")) {
                return Some(Lightbar::Multi {
                    dir: led.clone(),
                    order: [r, g, b],
                    channels: names.len(),
                    max: read_u32(&led.join("max_brightness")).unwrap_or(255),
                });
            }
        }
        let colour = |suffix: &str| {
            leds.iter()
                .find(|l| l.to_string_lossy().ends_with(suffix))
                .cloned()
        };
        let (r, g, b) = (colour(":red")?, colour(":green")?, colour(":blue")?);
        let max = [&r, &g, &b].map(|l| read_u32(&l.join("max_brightness")).unwrap_or(255));
        Some(Lightbar::Rgb {
            leds: [r, g, b],
            max,
        })
    }

    /// The power supply directory with `capacity` and `status`, under the HID device.
    pub fn battery(&self) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = fs::read_dir(self.parent.join("power_supply"))
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("capacity").exists())
            .collect();
        dirs.sort();
        dirs.into_iter().next()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lightbar {
    Rgb {
        leds: [PathBuf; 3],
        max: [u32; 3],
    },
    Multi {
        dir: PathBuf,
        order: [usize; 3],
        channels: usize,
        max: u32,
    },
}

impl Lightbar {
    /// Tries to open each brightness file for writing, since a read-only sysfs mount refuses only then.
    pub fn writable(&self) -> bool {
        let open = |p: PathBuf| fs::OpenOptions::new().write(true).open(p).is_ok();
        match self {
            Lightbar::Rgb { leds, .. } => leds.iter().all(|l| open(l.join("brightness"))),
            Lightbar::Multi { dir, .. } => {
                open(dir.join("multi_intensity")) && open(dir.join("brightness"))
            }
        }
    }

    pub fn set(&self, rgb: [u8; 3]) -> io::Result<()> {
        let scale = |v: u8, max: u32| u64::from(v) * u64::from(max) / 255;
        match self {
            Lightbar::Rgb { leds, max } => {
                for i in 0..3 {
                    fs::write(
                        leds[i].join("brightness"),
                        scale(rgb[i], max[i]).to_string(),
                    )?;
                }
                Ok(())
            }
            Lightbar::Multi {
                dir,
                order,
                channels,
                max,
            } => {
                let mut values = vec![0u64; *channels];
                for (i, &slot) in order.iter().enumerate() {
                    values[slot] = scale(rgb[i], *max);
                }
                let line: Vec<String> = values.iter().map(u64::to_string).collect();
                fs::write(dir.join("multi_intensity"), line.join(" "))?;
                fs::write(dir.join("brightness"), max.to_string())
            }
        }
    }
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_u32(path: &Path) -> Option<u32> {
    read_trim(path)?.parse().ok()
}

fn kind_of(name: &str, props: u64) -> NodeKind {
    if props & PROP_ACCELEROMETER != 0 || name.ends_with("Motion Sensors") {
        NodeKind::Motion
    } else if props & (PROP_POINTER | PROP_BUTTONPAD) != 0 || name.ends_with("Touchpad") {
        NodeKind::Touch
    } else {
        NodeKind::Pad
    }
}

fn event_number(dev: &Path) -> u32 {
    dev.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("event"))
        .and_then(|n| n.parse().ok())
        .unwrap_or(u32::MAX)
}

/// Every DS4 with a pad node whose device file exists, ordered by that node's event number.
pub fn find(paths: &Paths) -> Vec<Ds4> {
    let Ok(entries) = fs::read_dir(paths.sys.join("dev/char")) else {
        return Vec::new();
    };
    let mut groups: BTreeMap<(PathBuf, String), Vec<Node>> = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((major, _)) = name.to_str().and_then(|n| n.split_once(':')) else {
            continue;
        };
        if major != EVDEV_MAJOR {
            continue;
        }
        let Ok(event_dir) = fs::canonicalize(entry.path()) else {
            continue;
        };
        let Some(event) = event_dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.starts_with("event"))
        else {
            continue;
        };
        let dev = paths.dev_input.join(event);
        let Some(input) = event_dir.parent().map(Path::to_path_buf) else {
            continue;
        };
        let vendor = read_trim(&input.join("id/vendor"));
        let product = read_trim(&input.join("id/product"));
        if vendor.as_deref() != Some(SONY)
            || !product.is_some_and(|p| DS4_PRODUCTS.contains(&p.as_str()))
        {
            continue;
        }
        if !dev.exists() {
            continue;
        }
        let node_name = read_trim(&input.join("name")).unwrap_or_default();
        let props = read_trim(&input.join("properties"))
            .and_then(|p| u64::from_str_radix(&p, 16).ok())
            .unwrap_or(0);
        let phys = read_trim(&input.join("phys")).unwrap_or_default();
        let parent = input
            .ancestors()
            .skip(1)
            .find(|p| p.file_name().is_none_or(|n| n != "input"))
            .map(Path::to_path_buf)
            .unwrap_or_default();
        groups.entry((parent, phys)).or_default().push(Node {
            kind: kind_of(&node_name, props),
            dev,
            sysfs: input,
            name: node_name,
        });
    }
    let mut pads: Vec<Ds4> = groups
        .into_iter()
        .filter_map(|((parent, phys), mut nodes)| {
            nodes.sort_by_key(|n| (n.kind, event_number(&n.dev)));
            nodes.dedup_by_key(|n| n.kind);
            nodes
                .iter()
                .any(|n| n.kind == NodeKind::Pad)
                .then_some(Ds4 {
                    nodes,
                    phys,
                    parent,
                })
        })
        .collect();
    pads.sort_by_key(|p| p.node(NodeKind::Pad).map(|n| event_number(&n.dev)));
    pads
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let root = std::env::temp_dir().join(format!(
                "padwire-sysfs-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("sys/dev/char")).unwrap();
            fs::create_dir_all(root.join("dev/input")).unwrap();
            Self(root)
        }

        fn paths(&self) -> Paths {
            Paths {
                sys: self.0.join("sys"),
                dev_input: self.0.join("dev/input"),
            }
        }

        fn file(&self, rel: &str, text: &str) {
            let p = self.0.join("sys").join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }

        /// Adds an input device under `parent` with its event node, its `/sys/dev/char` link and its device file.
        #[allow(clippy::too_many_arguments)]
        fn input(
            &self,
            parent: &str,
            input: u32,
            event: u32,
            ids: (&str, &str),
            name: &str,
            props: &str,
            phys: &str,
        ) {
            let dir = format!("{parent}/input/input{input}");
            self.file(&format!("{dir}/name"), &format!("{name}\n"));
            self.file(&format!("{dir}/phys"), &format!("{phys}\n"));
            self.file(&format!("{dir}/properties"), &format!("{props}\n"));
            self.file(&format!("{dir}/id/vendor"), &format!("{}\n", ids.0));
            self.file(&format!("{dir}/id/product"), &format!("{}\n", ids.1));
            self.file(
                &format!("{dir}/event{event}/dev"),
                &format!("13:{}\n", 64 + event),
            );
            let link = self.0.join(format!("sys/dev/char/13:{}", 64 + event));
            symlink(format!("../../{dir}/event{event}"), link).unwrap();
            fs::write(self.0.join(format!("dev/input/event{event}")), "").unwrap();
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const HID: &str = "devices/platform/soc/bt/hci0/hci0:11/0005:054C:09CC.0003";
    const DS4: (&str, &str) = ("054c", "09cc");

    fn bluetooth_ds4(t: &Tree) {
        let n = "Sony Interactive Entertainment Wireless Controller";
        t.input(HID, 7, 5, DS4, n, "0", "a4:ae:12:00:00:01");
        t.input(
            HID,
            8,
            6,
            DS4,
            &format!("{n} Motion Sensors"),
            "40",
            "a4:ae:12:00:00:01",
        );
        t.input(
            HID,
            9,
            7,
            DS4,
            &format!("{n} Touchpad"),
            "5",
            "a4:ae:12:00:00:01",
        );
    }

    #[test]
    fn groups_a_bluetooth_ds4() {
        let t = Tree::new();
        bluetooth_ds4(&t);
        t.input(
            "devices/virtual/input",
            3,
            2,
            ("046d", "c52b"),
            "Logitech Receiver",
            "0",
            "usb-1",
        );
        t.file("devices/virtual/misc/uinput/dev", "10:223\n");
        symlink(
            "../../devices/virtual/misc/uinput",
            t.0.join("sys/dev/char/10:223"),
        )
        .unwrap();
        let found = find(&t.paths());
        assert_eq!(found.len(), 1);
        let kinds: Vec<NodeKind> = found[0].nodes.iter().map(|n| n.kind).collect();
        assert_eq!(kinds, NodeKind::ALL);
        assert_eq!(found[0].nodes[0].dev, t.0.join("dev/input/event5"));
        assert!(found[0].parent.ends_with("0005:054C:09CC.0003"));
    }

    #[test]
    fn skips_nodes_without_device_files() {
        let t = Tree::new();
        bluetooth_ds4(&t);
        fs::remove_file(t.0.join("dev/input/event6")).unwrap();
        let found = find(&t.paths());
        assert_eq!(found[0].nodes.len(), 2);
        assert!(found[0].node(NodeKind::Motion).is_none());
        fs::remove_file(t.0.join("dev/input/event5")).unwrap();
        assert!(find(&t.paths()).is_empty());
    }

    #[test]
    fn splits_virtual_pads_by_phys() {
        let t = Tree::new();
        let v = "devices/virtual/input";
        t.input(v, 20, 30, DS4, "Wireless Controller", "0", "fake-a");
        t.input(
            v,
            21,
            31,
            DS4,
            "Wireless Controller Motion Sensors",
            "40",
            "fake-a",
        );
        t.input(v, 22, 32, DS4, "Wireless Controller", "0", "fake-b");
        let found = find(&t.paths());
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].phys.as_str(), found[0].nodes.len()),
            ("fake-a", 2)
        );
        assert_eq!(
            (found[1].phys.as_str(), found[1].nodes.len()),
            ("fake-b", 1)
        );
    }

    #[test]
    fn sony_rgb_leds() {
        let t = Tree::new();
        bluetooth_ds4(&t);
        for c in ["red", "green", "blue", "global"] {
            t.file(
                &format!("{HID}/leds/0005:054C:09CC.0003:{c}/brightness"),
                "0\n",
            );
            t.file(
                &format!("{HID}/leds/0005:054C:09CC.0003:{c}/max_brightness"),
                "255\n",
            );
        }
        let pad = &find(&t.paths())[0];
        let bar = pad.lightbar().unwrap();
        assert!(bar.writable());
        bar.set([255, 128, 0]).unwrap();
        let read = |c: &str| {
            fs::read_to_string(
                pad.parent
                    .join(format!("leds/0005:054C:09CC.0003:{c}/brightness")),
            )
            .unwrap()
        };
        assert_eq!(
            (read("red"), read("green"), read("blue")),
            ("255".into(), "128".into(), "0".into())
        );
    }

    #[test]
    fn playstation_multicolour_led() {
        let t = Tree::new();
        bluetooth_ds4(&t);
        let led = format!("{HID}/leds/input7:rgb:indicator");
        t.file(&format!("{led}/multi_index"), "red green blue\n");
        t.file(&format!("{led}/multi_intensity"), "0 0 0\n");
        t.file(&format!("{led}/brightness"), "0\n");
        t.file(&format!("{led}/max_brightness"), "255\n");
        let pad = &find(&t.paths())[0];
        let bar = pad.lightbar().unwrap();
        assert!(matches!(
            bar,
            Lightbar::Multi {
                order: [0, 1, 2],
                ..
            }
        ));
        bar.set([10, 20, 30]).unwrap();
        let dir = pad.parent.join("leds/input7:rgb:indicator");
        assert_eq!(
            fs::read_to_string(dir.join("multi_intensity")).unwrap(),
            "10 20 30"
        );
        assert_eq!(fs::read_to_string(dir.join("brightness")).unwrap(), "255");
    }

    #[test]
    fn battery_under_the_hid_device() {
        let t = Tree::new();
        bluetooth_ds4(&t);
        let pad = &find(&t.paths())[0];
        assert!(pad.battery().is_none());
        assert!(pad.lightbar().is_none());
        t.file(
            &format!("{HID}/power_supply/ps-controller-battery-a4:ae:12:00:00:01/capacity"),
            "55\n",
        );
        assert!(
            pad.battery()
                .unwrap()
                .ends_with("ps-controller-battery-a4:ae:12:00:00:01")
        );
    }

    #[test]
    fn groups_a_uhid_ds4_as_on_the_screen() {
        let t = Tree::new();
        let uhid = "devices/virtual/misc/uhid/0005:054C:09CC.0004";
        let n = "Wireless Controller";
        t.input(uhid, 15, 3, DS4, n, "0", "");
        t.input(uhid, 16, 4, DS4, &format!("{n} Motion Sensors"), "40", "");
        t.input(uhid, 17, 5, DS4, &format!("{n} Touchpad"), "5", "");
        let found = find(&t.paths());
        assert_eq!(found.len(), 1);
        let kinds: Vec<NodeKind> = found[0].nodes.iter().map(|n| n.kind).collect();
        assert_eq!(kinds, NodeKind::ALL);
        assert!(found[0].parent.ends_with("uhid/0005:054C:09CC.0004"));
        assert!(found[0].lightbar().is_none());
        assert!(found[0].battery().is_none());
    }
}
