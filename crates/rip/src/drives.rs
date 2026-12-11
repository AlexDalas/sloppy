//! Listing optical drives without opening them, ejecting, and the tray.
//!
//! Linux reads sysfs (`/sys/class/block/sr*`); Windows asks for drive letters
//! of type CD-ROM. Neither touches the disc, so this is safe while another
//! program is ripping. [`eject`] and [`close_tray`] open a drive (the maintainer
//! agreed, decision 0004: cyanrip cannot eject without ripping), and so does
//! [`tray`] on Linux (decided 8 Dec 2026: show an open tray); the core asks
//! only drives with no disc, never one being ripped.

/// An optical drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// What to pass to `cyanrip -d`: `/dev/sr0` or `D:`.
    pub path: String,
    pub vendor: Option<String>,
    pub model: Option<String>,
}

impl Drive {
    /// "HL-DT-ST DVDRAM GP65NB60", if the model is known.
    pub fn model_name(&self) -> Option<String> {
        match (&self.vendor, &self.model) {
            (Some(v), Some(m)) => Some(format!("{v} {m}")),
            (None, Some(m)) => Some(m.clone()),
            _ => None,
        }
    }

    /// What the user sees. Linux: "HL-DT-ST DVDRAM GP65NB60", or the path
    /// if the model is unknown. Windows: the letter first, as Explorer shows
    /// it ("F: HL-DT-ST DVDRAM GP65NB60"; Decided 8 Dec 2026: the letter is
    /// how users there tell drives apart).
    pub fn describe(&self) -> String {
        match self.model_name() {
            Some(name) if is_drive_letter(&self.path) => format!("{} {name}", self.path),
            Some(name) => name,
            None => self.path.clone(),
        }
    }
}

/// `D:`: a Windows drive path.
fn is_drive_letter(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// What Windows says about a drive (`IOCTL_STORAGE_QUERY_PROPERTY`,
/// `StorageDeviceProperty`): bus type, vendor and model.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct DeviceDescriptor {
    bus_type: i32,
    vendor: Option<String>,
    model: Option<String>,
}

/// `BusTypeFileBackedVirtual`: an ISO file mounted by Explorer.
#[cfg_attr(not(windows), allow(dead_code))]
const BUS_FILE_BACKED_VIRTUAL: i32 = 15;

/// Read a `STORAGE_DEVICE_DESCRIPTOR` from raw bytes (no pointer casts, so
/// a short or odd reply is simply `None`).
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_descriptor(buf: &[u8]) -> Option<DeviceDescriptor> {
    let u32_at = |at: usize| -> Option<u32> {
        let b: [u8; 4] = buf.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(b))
    };
    // A NUL-terminated ASCII string at `offset` (0 = none), trimmed.
    let string_at = |field: usize| -> Option<String> {
        let off = usize::try_from(u32_at(field)?).ok()?;
        if off == 0 {
            return None;
        }
        let rest = buf.get(off..)?;
        let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        let s = String::from_utf8_lossy(&rest[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let bus_type = i32::from_le_bytes(buf.get(28..32)?.try_into().ok()?);
    Some(DeviceDescriptor {
        bus_type,
        vendor: string_at(12),
        model: string_at(16),
    })
}

/// All optical drives on this computer, in a stable order.
pub fn list() -> Vec<Drive> {
    let mut drives = platform::list();
    drives.sort_by_key(|d| natural_key(&d.path));
    drives
}

/// Something that changes when the disc in `drive` changes, read without
/// opening the drive; `None` when the drive is empty, its tray is open, or
/// it is unknown.
///
/// Linux: udev's record of the disc (`ID_CDROM_MEDIA*`, rewritten by udev's
/// `cdrom_id` after every media change the kernel reports; the kernel checks
/// drives every 2 s). sysfs `size` alone is not enough: it keeps the old
/// disc's size after an eject. Without udev (rare), the size is used.
/// Windows: the CD volume's serial number.
pub fn media_key(drive: &str) -> Option<u64> {
    platform::media_key(drive)
}

/// Open the tray of `drive` (unlocking it first on Linux). Blocking: the
/// drive may take a second.
pub fn eject(drive: &str) -> Result<(), String> {
    platform::eject(drive)
}

/// What a drive says about its tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tray {
    Open,
    /// Closed, with no disc.
    Closed,
    /// Closed, and a disc is going in or is in (the drive is getting it
    /// ready; it shows up as media a moment later).
    Loading,
    /// The drive cannot say (an error; no permission; an old drive).
    #[default]
    Unknown,
}

/// Ask `drive` about its tray. Linux: `CDROM_DRIVE_STATUS`, the query
/// `eject` and udev's `cdrom_id` use (opened with `O_NONBLOCK`, so the
/// kernel does not close the tray). Windows: the SCSI TEST UNIT READY
/// command, whose "not ready" answer says "no disc, tray open" or "no disc,
/// tray closed" (the same answer Linux reads underneath).
pub fn tray(drive: &str) -> Tray {
    platform::tray(drive)
}

/// A TEST UNIT READY answer as a tray state: SCSI status 0 is a disc that
/// is ready; "check condition" (2) carries fixed-format sense data. Not
/// ready, medium not present (02/3A) with qualifier 02 is "tray open", 01
/// "tray closed" (as Linux's `sr` driver reads them); "becoming ready"
/// (02/04) and "medium may have changed" (06/28) are a disc going in.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn tray_from_sense(scsi_status: u8, sense: &[u8]) -> Tray {
    const GOOD: u8 = 0;
    const CHECK_CONDITION: u8 = 2;
    match scsi_status {
        GOOD => Tray::Loading,
        CHECK_CONDITION if sense.len() >= 14 && matches!(sense[0] & 0x7f, 0x70 | 0x71) => {
            let key = sense[2] & 0x0f;
            match (key, sense[12], sense[13]) {
                (0x02, 0x3a, 0x02) => Tray::Open,
                (0x02, 0x3a, 0x01) => Tray::Closed,
                (0x02, 0x04, _) | (0x06, 0x28, _) => Tray::Loading,
                _ => Tray::Unknown,
            }
        }
        _ => Tray::Unknown,
    }
}

/// Close the tray of `drive` (a slot-loading or laptop drive cannot: an
/// error). Blocking: the drive may take a few seconds.
pub fn close_tray(drive: &str) -> Result<(), String> {
    platform::close_tray(drive)
}

/// Where the core looks for drives and discs. The real one is
/// [`SystemDrives`]; tests use a fake.
pub trait DiscSensor: Send + Sync + 'static {
    fn drives(&self) -> Vec<Drive>;
    /// See [`media_key`].
    fn media_key(&self, drive: &str) -> Option<u64>;
    /// See [`eject`].
    fn eject(&self, drive: &str) -> Result<(), String>;
    /// See [`tray`].
    fn tray(&self, _drive: &str) -> Tray {
        Tray::Unknown
    }
    /// See [`close_tray`].
    fn close_tray(&self, drive: &str) -> Result<(), String> {
        Err(format!("{drive}: closing the tray is not supported here"))
    }
}

/// The computer's own drives.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemDrives;

impl DiscSensor for SystemDrives {
    fn drives(&self) -> Vec<Drive> {
        list()
    }
    fn media_key(&self, drive: &str) -> Option<u64> {
        media_key(drive)
    }
    fn eject(&self, drive: &str) -> Result<(), String> {
        eject(drive)
    }
    fn tray(&self, drive: &str) -> Tray {
        tray(drive)
    }
    fn close_tray(&self, drive: &str) -> Result<(), String> {
        close_tray(drive)
    }
}

/// Sort `/dev/sr10` after `/dev/sr2`.
fn natural_key(path: &str) -> (String, u32) {
    let digits: String = path
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect();
    let n = digits
        .chars()
        .rev()
        .collect::<String>()
        .parse()
        .unwrap_or(0);
    (
        path.trim_end_matches(|c: char| c.is_ascii_digit())
            .to_string(),
        n,
    )
}

#[cfg(target_os = "linux")]
mod platform {
    use super::Drive;
    use std::path::Path;

    pub fn list() -> Vec<Drive> {
        list_in(Path::new("/sys/class/block"), Path::new("/dev"))
    }

    const CDROMEJECT: libc::c_ulong = 0x5309;
    const CDROMCLOSETRAY: libc::c_ulong = 0x5319;
    const CDROM_DRIVE_STATUS: libc::c_ulong = 0x5326;
    const CDROM_LOCKDOOR: libc::c_ulong = 0x5329;
    /// `CDSL_CURRENT`: the drive itself (not a slot of a changer).
    const CDSL_CURRENT: libc::c_int = libc::c_int::MAX;
    const CDS_NO_DISC: libc::c_int = 1;
    const CDS_TRAY_OPEN: libc::c_int = 2;
    const CDS_DRIVE_NOT_READY: libc::c_int = 3;
    const CDS_DISC_OK: libc::c_int = 4;

    /// Open the drive without waiting for a disc. `O_NONBLOCK` also keeps
    /// the kernel from closing an open tray on open.
    fn open(drive: &str) -> Result<std::fs::File, String> {
        use std::os::unix::fs::OpenOptionsExt;
        if !drive.starts_with("/dev/sr") {
            return Err(format!("{drive} is not an optical drive"));
        }
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(drive)
            .map_err(|e| format!("{drive}: {e}"))
    }

    pub fn tray(drive: &str) -> super::Tray {
        use std::os::fd::AsRawFd;
        let Ok(file) = open(drive) else {
            return super::Tray::Unknown;
        };
        // SAFETY: fd is open for the life of `file`; the ioctl takes an
        // integer argument, not a pointer.
        let status =
            unsafe { libc::ioctl(file.as_raw_fd(), CDROM_DRIVE_STATUS as _, CDSL_CURRENT) };
        tray_of(status)
    }

    /// `CDROM_DRIVE_STATUS`'s answer. "Not ready" is a disc going in (the
    /// tray is closed).
    pub(super) fn tray_of(status: libc::c_int) -> super::Tray {
        match status {
            CDS_TRAY_OPEN => super::Tray::Open,
            CDS_NO_DISC => super::Tray::Closed,
            CDS_DRIVE_NOT_READY | CDS_DISC_OK => super::Tray::Loading,
            _ => super::Tray::Unknown,
        }
    }

    pub fn close_tray(drive: &str) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        let file = open(drive)?;
        // SAFETY: fd is open for the life of `file`; no argument is read.
        let r = unsafe { libc::ioctl(file.as_raw_fd(), CDROMCLOSETRAY as _, 0) };
        if r == 0 {
            Ok(())
        } else {
            Err(format!("{drive}: {}", std::io::Error::last_os_error()))
        }
    }

    /// `CDROM_LOCKDOOR` 0 (unlock), then `CDROMEJECT`, as util-linux
    /// `eject` does. `O_NONBLOCK` opens the drive even with no disc.
    pub fn eject(drive: &str) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        let file = open(drive)?;
        let fd = file.as_raw_fd();
        // SAFETY: fd is open for the life of `file`; both ioctls take an
        // integer argument, not a pointer.
        unsafe {
            libc::ioctl(fd, CDROM_LOCKDOOR as _, 0);
        }
        // SAFETY: as above.
        let r = unsafe { libc::ioctl(fd, CDROMEJECT as _, 0) };
        if r == 0 {
            Ok(())
        } else {
            Err(format!("{drive}: {}", std::io::Error::last_os_error()))
        }
    }

    pub fn media_key(drive: &str) -> Option<u64> {
        media_key_in(
            Path::new("/sys/class/block"),
            Path::new("/run/udev/data"),
            drive,
        )
    }

    /// udev's `ID_CDROM_MEDIA*` lines for `/dev/srN` (hashed), or `None`
    /// when udev says there is no disc. Falls back to sysfs `size`
    /// (512-byte sectors, 0 = no disc) when udev has no record.
    pub(super) fn media_key_in(sys: &Path, udev: &Path, drive: &str) -> Option<u64> {
        let name = Path::new(drive).file_name()?;
        let dev = std::fs::read_to_string(sys.join(name).join("dev")).ok();
        let record =
            dev.and_then(|d| std::fs::read_to_string(udev.join(format!("b{}", d.trim()))).ok());
        if let Some(record) = record {
            let media: Vec<&str> = record
                .lines()
                .filter(|l| l.starts_with("E:ID_CDROM_MEDIA"))
                .collect();
            if !media.contains(&"E:ID_CDROM_MEDIA=1") {
                return None;
            }
            // FNV-1a over the media lines; never 0.
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in media.join("\n").bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            return Some(h | 1);
        }
        let size: u64 = std::fs::read_to_string(sys.join(name).join("size"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        (size > 0).then_some(size)
    }

    pub(super) fn list_in(sys: &Path, dev: &Path) -> Vec<Drive> {
        let Ok(entries) = std::fs::read_dir(sys) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if !name.starts_with("sr") {
                    return None;
                }
                let read = |f: &str| {
                    std::fs::read_to_string(e.path().join("device").join(f))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                };
                Some(Drive {
                    path: dev.join(&name).to_string_lossy().to_string(),
                    vendor: read("vendor"),
                    model: read("model"),
                })
            })
            .collect()
    }
}

#[cfg(windows)]
mod platform {
    use super::{BUS_FILE_BACKED_VIRTUAL, DeviceDescriptor, Drive, parse_descriptor};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };

    const DRIVE_CDROM: u32 = 5;

    pub fn list() -> Vec<Drive> {
        // SAFETY: no arguments; returns a bitmask of drive letters.
        let mask = unsafe { GetLogicalDrives() };
        (0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .filter_map(|i| {
                let letter = char::from(b'A' + i);
                let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
                // SAFETY: root is a valid NUL-terminated UTF-16 string.
                let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
                if kind != DRIVE_CDROM {
                    return None;
                }
                let desc = describe_device(letter);
                // A mounted ISO looks like a CD drive; it cannot be ripped.
                if desc
                    .as_ref()
                    .is_some_and(|d| d.bus_type == BUS_FILE_BACKED_VIRTUAL)
                {
                    return None;
                }
                let (vendor, model) = desc.map_or((None, None), |d| (d.vendor, d.model));
                Some(Drive {
                    path: format!("{letter}:"),
                    vendor,
                    model,
                })
            })
            .collect()
    }

    /// Ask the drive's driver who it is. The device is opened with no
    /// access rights (no admin needed, the disc is not read or spun up).
    fn describe_device(letter: char) -> Option<DeviceDescriptor> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;
        use windows_sys::Win32::System::Ioctl::{
            IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
            StorageDeviceProperty,
        };
        let path: Vec<u16> = format!("\\\\.\\{letter}:")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: path is NUL-terminated; access 0 only allows queries.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut buf = [0u8; 1024];
        let mut returned: u32 = 0;
        // SAFETY: handle is valid until CloseHandle; the in and out buffers
        // live on this stack frame with the sizes passed.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                std::ptr::from_ref(&query).cast(),
                u32::try_from(std::mem::size_of::<STORAGE_PROPERTY_QUERY>()).unwrap_or(0),
                buf.as_mut_ptr().cast(),
                u32::try_from(buf.len()).unwrap_or(0),
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: handle came from CreateFileW above.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return None;
        }
        let len = usize::try_from(returned).unwrap_or(0).min(buf.len());
        parse_descriptor(&buf[..len])
    }

    /// `IOCTL_STORAGE_EJECT_MEDIA` on `\\.\D:`.
    pub fn eject(drive: &str) -> Result<(), String> {
        storage_ioctl(
            drive,
            windows_sys::Win32::System::Ioctl::IOCTL_STORAGE_EJECT_MEDIA,
        )
    }

    /// `IOCTL_STORAGE_LOAD_MEDIA`: close the tray.
    pub fn close_tray(drive: &str) -> Result<(), String> {
        storage_ioctl(
            drive,
            windows_sys::Win32::System::Ioctl::IOCTL_STORAGE_LOAD_MEDIA,
        )
    }

    /// TEST UNIT READY through SCSI pass-through, read for its sense data
    /// (see [`super::tray_from_sense`]). Read-only: nothing is written to
    /// the drive or the disc. Unknown if the drive cannot be asked.
    pub fn tray(drive: &str) -> super::Tray {
        use windows_sys::Win32::Foundation::{
            CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows_sys::Win32::Storage::IscsiDisc::{
            IOCTL_SCSI_PASS_THROUGH_DIRECT, SCSI_IOCTL_DATA_UNSPECIFIED, SCSI_PASS_THROUGH_DIRECT,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;

        #[repr(C)]
        struct WithSense {
            sptd: SCSI_PASS_THROUGH_DIRECT,
            sense: [u8; 32],
        }

        let Some(letter) = drive.chars().next().filter(char::is_ascii_alphabetic) else {
            return super::Tray::Unknown;
        };
        let path: Vec<u16> = format!("\\\\.\\{letter}:")
            .encode_utf16()
            .chain([0])
            .collect();
        // Pass-through wants read and write access; some setups only give
        // read access, which some drivers accept.
        let mut handle = INVALID_HANDLE_VALUE;
        for access in [GENERIC_READ | GENERIC_WRITE, GENERIC_READ] {
            // SAFETY: path is NUL-terminated; no security attributes or template.
            handle = unsafe {
                CreateFileW(
                    path.as_ptr(),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                break;
            }
        }
        if handle == INVALID_HANDLE_VALUE {
            return super::Tray::Unknown;
        }
        let mut req = WithSense {
            sptd: SCSI_PASS_THROUGH_DIRECT {
                Length: std::mem::size_of::<SCSI_PASS_THROUGH_DIRECT>() as u16,
                CdbLength: 6,
                SenseInfoLength: 32,
                DataIn: SCSI_IOCTL_DATA_UNSPECIFIED as u8,
                DataTransferLength: 0,
                TimeOutValue: 5,
                DataBuffer: std::ptr::null_mut(),
                SenseInfoOffset: std::mem::offset_of!(WithSense, sense) as u32,
                // TEST UNIT READY: opcode 0, all zero.
                Cdb: [0; 16],
                ..Default::default()
            },
            sense: [0; 32],
        };
        let size = std::mem::size_of::<WithSense>() as u32;
        let mut returned: u32 = 0;
        let req_ptr: *mut WithSense = &mut req;
        // SAFETY: handle is valid until CloseHandle; `req` is a properly
        // laid-out pass-through request with its sense buffer after it, used
        // as both input and output buffer; no data buffer is transferred.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_SCSI_PASS_THROUGH_DIRECT,
                req_ptr.cast(),
                size,
                req_ptr.cast(),
                size,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: handle came from CreateFileW above.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return super::Tray::Unknown;
        }
        super::tray_from_sense(req.sptd.ScsiStatus, &req.sense)
    }

    /// A storage ioctl with no buffers on `\\.\D:`.
    fn storage_ioctl(drive: &str, code: u32) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;
        let letter = drive
            .chars()
            .next()
            .filter(char::is_ascii_alphabetic)
            .ok_or_else(|| format!("{drive} is not a drive letter"))?;
        let path: Vec<u16> = format!("\\\\.\\{letter}:")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: path is NUL-terminated; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("{drive}: {}", std::io::Error::last_os_error()));
        }
        let mut returned: u32 = 0;
        // SAFETY: handle is valid until CloseHandle; no buffers are passed.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                code,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let err = std::io::Error::last_os_error();
        // SAFETY: handle came from CreateFileW above.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            Err(format!("{drive}: {err}"))
        } else {
            Ok(())
        }
    }

    pub fn media_key(drive: &str) -> Option<u64> {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SetThreadErrorMode,
        };
        let letter = drive.chars().next().filter(char::is_ascii_alphabetic)?;
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
        let mut serial: u32 = 0;
        let mut old_mode: u32 = 0;
        // SAFETY: plain flags; stops Windows asking "insert a disc" for an
        // empty drive. The old mode is put back below.
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old_mode) };
        // SAFETY: root is NUL-terminated; only the serial is asked for, the
        // other out-pointers are null with zero lengths.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        // SAFETY: as above.
        unsafe { SetThreadErrorMode(old_mode, std::ptr::null_mut()) };
        // An audio CD has a volume ("Audio CD"); serial 0 still means a disc.
        (ok != 0).then_some(u64::from(serial) | (1 << 32))
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    pub fn list() -> Vec<super::Drive> {
        Vec::new()
    }
    pub fn media_key(_drive: &str) -> Option<u64> {
        None
    }
    pub fn eject(drive: &str) -> Result<(), String> {
        Err(format!("{drive}: ejecting is not supported here"))
    }
    pub fn tray(_drive: &str) -> super::Tray {
        super::Tray::Unknown
    }
    pub fn close_tray(drive: &str) -> Result<(), String> {
        Err(format!("{drive}: closing the tray is not supported here"))
    }
}

#[cfg(test)]
mod any_os_tests {
    use super::*;

    fn drive(path: &str, model: Option<&str>) -> Drive {
        Drive {
            path: path.into(),
            vendor: model.map(|_| "HL-DT-ST".into()),
            model: model.map(Into::into),
        }
    }

    #[test]
    fn windows_names_keep_the_letter() {
        assert_eq!(
            drive("F:", Some("DVDRAM GP65NB60")).describe(),
            "F: HL-DT-ST DVDRAM GP65NB60"
        );
        assert_eq!(drive("F:", None).describe(), "F:");
        assert_eq!(
            drive("/dev/sr0", Some("BD-RE BP60NB10")).describe(),
            "HL-DT-ST BD-RE BP60NB10"
        );
        assert_eq!(drive("/dev/sr0", None).describe(), "/dev/sr0");
    }

    /// A `STORAGE_DEVICE_DESCRIPTOR` laid out as Windows returns it.
    fn descriptor(bus: i32, vendor: &str, model: &str) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        let v_off = b.len();
        b.extend(vendor.as_bytes());
        b.push(0);
        let m_off = b.len();
        b.extend(model.as_bytes());
        b.push(0);
        b[12..16].copy_from_slice(&u32::try_from(v_off).unwrap().to_le_bytes());
        b[16..20].copy_from_slice(&u32::try_from(m_off).unwrap().to_le_bytes());
        b[28..32].copy_from_slice(&bus.to_le_bytes());
        b
    }

    #[test]
    fn reads_device_descriptor() {
        // USB drive: bus 7; vendor and model padded with spaces.
        let d = parse_descriptor(&descriptor(7, "HL-DT-ST", "DVDRAM GP65NB60  ")).unwrap();
        assert_eq!(d.bus_type, 7);
        assert_eq!(d.vendor.as_deref(), Some("HL-DT-ST"));
        assert_eq!(d.model.as_deref(), Some("DVDRAM GP65NB60"));
        // Mounted ISO.
        let iso = parse_descriptor(&descriptor(15, "Msft", "Virtual DVD-ROM")).unwrap();
        assert_eq!(iso.bus_type, BUS_FILE_BACKED_VIRTUAL);
        // No vendor (offset 0), and replies too short or pointing past the end.
        let mut b = descriptor(7, "X", "Y");
        b[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_descriptor(&b).unwrap().vendor, None);
        b[16..20].copy_from_slice(&9999u32.to_le_bytes());
        assert_eq!(parse_descriptor(&b).unwrap().model, None);
        assert_eq!(parse_descriptor(&[0u8; 20]), None);
    }

    /// The real drives, read-only (no disc access). Prints what it finds.
    #[cfg(windows)]
    #[test]
    fn lists_real_windows_drives() {
        for d in list() {
            println!("{} -> {}", d.path, d.describe());
            assert!(is_drive_letter(&d.path));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// Windows reads the tray from TEST UNIT READY's sense data.
    #[test]
    fn tray_from_sense_data() {
        let sense = |key: u8, asc: u8, ascq: u8| {
            let mut s = [0u8; 18];
            s[0] = 0x70;
            s[2] = key;
            s[12] = asc;
            s[13] = ascq;
            s
        };
        assert_eq!(tray_from_sense(2, &sense(0x02, 0x3a, 0x02)), Tray::Open);
        assert_eq!(tray_from_sense(2, &sense(0x02, 0x3a, 0x01)), Tray::Closed);
        assert_eq!(tray_from_sense(2, &sense(0x02, 0x04, 0x01)), Tray::Loading);
        assert_eq!(tray_from_sense(2, &sense(0x06, 0x28, 0x00)), Tray::Loading);
        assert_eq!(tray_from_sense(0, &[]), Tray::Loading, "ready: a disc");
        // No qualifier: the drive does not say where the tray is.
        assert_eq!(tray_from_sense(2, &sense(0x02, 0x3a, 0x00)), Tray::Unknown);
        assert_eq!(tray_from_sense(2, &[0u8; 18]), Tray::Unknown, "no sense");
        assert_eq!(tray_from_sense(8, &sense(0x02, 0x3a, 0x02)), Tray::Unknown);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn tray_answers() {
        assert_eq!(platform::tray_of(2), Tray::Open);
        assert_eq!(platform::tray_of(1), Tray::Closed);
        assert_eq!(platform::tray_of(3), Tray::Loading);
        assert_eq!(platform::tray_of(4), Tray::Loading);
        assert_eq!(platform::tray_of(0), Tray::Unknown);
        assert_eq!(platform::tray_of(-1), Tray::Unknown);
    }

    #[test]
    fn reads_sysfs_layout() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        for (name, model) in [
            ("sr10", "DVDRAM_GP65NB60"),
            ("sr2", "BD-RE_BP60NB10"),
            ("sda", "disk"),
        ] {
            let d = sys.join(name).join("device");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("vendor"), "HL-DT-ST\n").unwrap();
            std::fs::write(d.join("model"), format!("{model}  \n")).unwrap();
        }
        let mut drives = platform::list_in(&sys, std::path::Path::new("/dev"));
        drives.sort_by_key(|d| natural_key(&d.path));
        assert_eq!(drives.len(), 2);
        assert_eq!(drives[0].path, "/dev/sr2");
        assert_eq!(drives[1].describe(), "HL-DT-ST DVDRAM_GP65NB60");
    }

    #[test]
    fn media_key_without_udev_is_the_disc_size() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        let udev = dir.path().join("udev");
        std::fs::create_dir_all(sys.join("sr0")).unwrap();
        std::fs::create_dir_all(sys.join("sr1")).unwrap();
        std::fs::write(sys.join("sr0/size"), "794952\n").unwrap();
        std::fs::write(sys.join("sr1/size"), "0\n").unwrap();
        assert_eq!(
            platform::media_key_in(&sys, &udev, "/dev/sr0"),
            Some(794_952)
        );
        assert_eq!(platform::media_key_in(&sys, &udev, "/dev/sr1"), None);
        assert_eq!(platform::media_key_in(&sys, &udev, "/dev/sr9"), None);
    }

    /// Seen on a test PC: after an eject the size stays, udev knows better.
    #[test]
    fn media_key_follows_udev() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        let udev = dir.path().join("udev");
        std::fs::create_dir_all(&udev).unwrap();
        for (name, dev) in [("sr0", "11:0"), ("sr2", "11:2"), ("sr3", "11:3")] {
            std::fs::create_dir_all(sys.join(name)).unwrap();
            std::fs::write(sys.join(name).join("dev"), format!("{dev}\n")).unwrap();
            std::fs::write(sys.join(name).join("size"), "794952\n").unwrap();
        }
        // Ejected: no ID_CDROM_MEDIA, but the stale size is still there.
        std::fs::write(udev.join("b11:0"), "E:ID_CDROM=1\nE:ID_CDROM_CD=1\n").unwrap();
        let disc = |tracks: u32| {
            format!(
                "E:ID_CDROM=1\nE:ID_CDROM_MEDIA=1\nE:ID_CDROM_MEDIA_CD=1\nE:ID_CDROM_MEDIA_TRACK_COUNT_AUDIO={tracks}\nE:ID_MODEL=X\n"
            )
        };
        std::fs::write(udev.join("b11:2"), disc(15)).unwrap();
        std::fs::write(udev.join("b11:3"), disc(10)).unwrap();
        assert_eq!(platform::media_key_in(&sys, &udev, "/dev/sr0"), None);
        let a = platform::media_key_in(&sys, &udev, "/dev/sr2");
        let b = platform::media_key_in(&sys, &udev, "/dev/sr3");
        assert!(a.is_some() && b.is_some() && a != b);
    }
}
