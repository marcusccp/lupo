use gpui_kit::assets::icon_assets;

// GPUI 0.11 component defaults and the Lucide icons used by Lupo.
icon_assets!(pub(crate) LupoAssets, [
    ALargeSmall,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Asterisk,
    Ban,
    Battery,
    BatteryCharging,
    BatteryFull,
    BatteryLow,
    BatteryMedium,
    BatteryWarning,
    Bell,
    BookOpen,
    Bot,
    Building2,
    Calendar,
    CaseSensitive,
    ChartPie,
    Check,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronsUpDown,
    CircleAlert,
    CircleCheck,
    CirclePause,
    CircleUser,
    CircleX,
    ClipboardPaste,
    Close,
    Copy,
    Cpu,
    Dash,
    Delete,
    Download,
    Ellipsis,
    EllipsisVertical,
    ExternalLink,
    Eye,
    EyeOff,
    File,
    FilePlay,
    FileText,
    Folder,
    FolderClosed,
    FolderOpen,
    Frame,
    GalleryVerticalEnd,
    Github,
    Globe,
    HardDrive,
    Heart,
    HeartOff,
    Image,
    Inbox,
    Info,
    Inspector,
    LayoutDashboard,
    ListX,
    Loader,
    LoaderCircle,
    LogIn,
    Map,
    Maximize,
    Maximize2,
    MemoryStick,
    Menu,
    Mic,
    Minimize,
    Minus,
    Moon,
    Music,
    Network,
    Palette,
    PanelBottom,
    PanelBottomOpen,
    PanelLeft,
    PanelLeftClose,
    PanelLeftOpen,
    PanelRight,
    PanelRightClose,
    PanelRightOpen,
    Pause,
    Play,
    Plus,
    Redo,
    Redo2,
    RefreshCw,
    Replace,
    ResizeCorner,
    RotateCcw,
    RotateCw,
    Save,
    Search,
    Settings,
    Settings2,
    SlidersHorizontal,
    SortAscending,
    SortDescending,
    Square,
    SquareTerminal,
    Star,
    StarFill,
    StarOff,
    Sun,
    SunMoon,
    Tag,
    ThumbsDown,
    ThumbsUp,
    TriangleAlert,
    Undo,
    Undo2,
    User,
    WindowClose,
    WindowMaximize,
    WindowMinimize,
    WindowRestore,
    X,
]);

#[cfg(test)]
mod tests {
    use super::LupoAssets;
    use gpui_kit::{
        AssetSource,
        assets::{Assets, IconName},
    };
    use std::{collections::BTreeSet, fs, path::Path};

    fn collect_lucide_names(dir: &Path, names: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                collect_lucide_names(&path, names);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = fs::read_to_string(&path).unwrap();
                for usage in source.split("Lucide::").skip(1) {
                    let name = usage
                        .split(|ch: char| !ch.is_ascii_alphanumeric())
                        .next()
                        .unwrap();
                    if !name.is_empty() {
                        names.insert(name.to_owned());
                    }
                }
            }
        }
    }

    #[test]
    fn embeds_exactly_the_app_and_default_component_icons() {
        let mut names = BTreeSet::new();
        collect_lucide_names(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut names,
        );
        assert!(!names.is_empty());

        let mut paths: BTreeSet<_> = Assets.list("icons/").unwrap().into_iter().collect();
        for &icon in IconName::ALL {
            if names.remove(&format!("{icon:?}")) {
                paths.insert(icon.path());
            }
        }
        assert!(names.is_empty(), "unknown Lucide icons: {names:?}");

        for path in &paths {
            let bytes = LupoAssets.load(path).unwrap();
            assert!(
                bytes.is_some_and(|bytes| !bytes.is_empty()),
                "missing {path}"
            );
        }
        assert_eq!(
            LupoAssets
                .list("icons/")
                .unwrap()
                .into_iter()
                .collect::<BTreeSet<_>>(),
            paths
        );
    }
}
