//! The [`Transport`] abstraction.
//!
//! A transport is the *only* component allowed to talk to the hardware. UI and
//! CLI code must go through this trait (directly for now, via `clevod` later).
//!
//! Implementations must never invent success: unsupported capabilities,
//! unverified firmware ABIs and firmware rejections are reported as structured
//! [`TransportError`] values.

use crate::error::TransportResult;

pub mod acpi_call;
pub mod capability;
pub mod driver;
pub mod error;
pub mod keyboard;
pub mod mock;

pub use acpi_call::AcpiCallTransport;
pub use capability::read_capabilities;
pub use driver::DriverTransport;
pub use error::TransportError;
pub use keyboard::{
    brightness_raw, build_feature_report, build_get_feature_report, AcpiKeyboard, Color,
    HidKeyboard, Keyboard, KeyboardError, KeyboardInfo, KeyboardMode, KeyboardSnapshot,
    KeyboardZone, MockKeyboard, ACPI_KEYBOARD_MODES, ALL_KEYBOARD_MODES, BRIGHTNESS_PERCENT_MAX,
    DEFAULT_ACPI_KEYBOARD_PATH, ITE_PRODUCT_ID, ITE_USAGE, ITE_USAGE_PAGE, ITE_VENDOR_ID,
    KEYBOARD_COLS, KEYBOARD_ROWS, USB_HID_KEYBOARD_MODES,
};
pub use mock::{Fixture, FixtureEntry, FixtureMeta, MockTransport};

/// Which backend a transport is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    /// Replay from recorded fixtures; never touches hardware.
    Mock,
    /// Linux `/proc/acpi/call` backend (read-only).
    AcpiCall,
    /// The in-tree `clevo-cc` kernel driver's sysfs/hwmon interface (read/write).
    Driver,
}

/// The command payload size, re-exported for callers.
pub const PAYLOAD_BYTES: usize = clevo_proto::constants::PAYLOAD_LEN;

/// Graphics MUX modes defined by the firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MuxMode {
    /// Integrated graphics only.
    Integrated = 1,
    /// Discrete graphics with direct display output.
    Discrete = 2,
    /// Integrated display output with the discrete GPU available for rendering.
    Hybrid = 3,
}

impl MuxMode {
    /// Convert a raw firmware MUX mode value (`1..=3`) into a [`MuxMode`].
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Integrated),
            2 => Some(Self::Discrete),
            3 => Some(Self::Hybrid),
            _ => None,
        }
    }

    /// Canonical name for this MUX mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Integrated => "integrated",
            Self::Discrete => "discrete",
            Self::Hybrid => "hybrid",
        }
    }
}

/// One snapshot of the kernel driver's MUX interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxStatus {
    /// Mode reported by the firmware for this boot.
    pub current_mode: u8,
    /// Supported modes, with bit zero corresponding to mode 1.
    pub supported_mask: u8,
    /// Last submitted mode since driver bind, or 0 if unknown.
    pub requested_mode: u8,
}

impl MuxStatus {
    /// List the supported modes decoded from `supported_mask` in ascending order.
    pub fn supported_modes(&self) -> Vec<MuxMode> {
        [MuxMode::Integrated, MuxMode::Discrete, MuxMode::Hybrid]
            .into_iter()
            .filter(|mode| (self.supported_mask & (1 << (*mode as u8 - 1))) != 0)
            .collect()
    }
}

/// Parse the kernel driver's `mux_status` sysfs output (e.g. `"3 6 0\n"`).
pub fn parse_mux_status_text(text: &str) -> Option<MuxStatus> {
    let mut fields = text.split_whitespace();
    let mut read_byte = || fields.next().and_then(|field| field.parse::<u8>().ok());
    let current_mode = read_byte()?;
    let supported_mask = read_byte()?;
    let requested_mode = read_byte()?;
    if !(1..=3).contains(&current_mode)
        || !(1..=0x07).contains(&supported_mask)
        || requested_mode > 3
        || fields.next().is_some()
    {
        return None;
    }
    Some(MuxStatus {
        current_mode,
        supported_mask,
        requested_mode,
    })
}

/// Snapshot of the EC performance register (`EC_RAM[0x01D9]`) read via H2RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EcPerfReg {
    /// Raw register byte at `EC_RAM[0x01D9]` (e.g. `0x84` performance, `0x81` mode4).
    pub raw: u8,
    /// Decoded `121/25` mode value from `raw & 0x0D`, when recognized.
    pub mode: Option<u8>,
}

/// Decode the EC performance register (`EC_RAM[0x01D9]`) into a logical `121/25` value.
///
/// High bits vary by OS/firmware (`0x8x` on Linux, `0x9x` on Windows); only
/// `raw & 0x0D` encodes the EC mode. `0x00` (`ECOK == 0` fallback) and `0xFF`
/// (unmapped bus read) are treated as unknown.
pub fn decode_ec_perf_reg(raw: u8) -> Option<u8> {
    if raw == 0x00 || raw == 0xFF {
        return None;
    }
    match raw & 0x0D {
        0x00 => Some(3),
        0x01 => Some(clevo_proto::command::POWER_MODE_MODE4),
        0x04 => Some(2),
        0x08 => Some(0),
        0x0C => Some(1),
        _ => None,
    }
}

/// Parse the kernel driver's `ec_perf_reg` sysfs output (e.g. `"0x81 mode4\n"`).
pub fn parse_ec_perf_reg_text(text: &str) -> Option<EcPerfReg> {
    let token = text.split_whitespace().next()?;
    let hex = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))?;
    let raw = u8::from_str_radix(hex, 16).ok()?;
    Some(EcPerfReg {
        raw,
        mode: decode_ec_perf_reg(raw),
    })
}

/// A channel that can execute DCHU commands and read/write app settings.
///
/// Implementations must be `Send + Sync` so a single transport can be shared by
/// a multi-threaded daemon (`clevod`) and polled from async tasks.
pub trait Transport: Send + Sync {
    /// Discover capabilities from page 7 or verified GCMD queries.
    fn read_capabilities(&self) -> TransportResult<clevo_proto::Capabilities> {
        capability::read_capabilities(self)
    }

    /// Execute a DCHU command with a 256-byte payload.
    ///
    /// Returns the raw response bytes (nominally `RSP_LEN` long) for the caller
    /// to parse with `clevo-proto`.
    fn execute(&self, command: u32, payload: &[u8; PAYLOAD_BYTES]) -> TransportResult<Vec<u8>>;

    /// Whether the backend exposes rotation periods without a full status read.
    fn supports_fan_periods(&self) -> bool {
        false
    }

    /// Read CPU, GPU1 and GPU2 rotation periods without issuing command 12.
    fn read_fan_periods(&self) -> TransportResult<[u16; 3]> {
        Err(TransportError::Unsupported(
            "direct fan periods unavailable".into(),
        ))
    }

    /// Read the active graphics mode and its supported targets.
    fn read_mux_status(&self) -> TransportResult<MuxStatus> {
        Err(TransportError::Unsupported(
            "graphics MUX unavailable".into(),
        ))
    }

    /// Submit a graphics mode for the next boot.
    fn set_mux_mode(&self, _mode: MuxMode) -> TransportResult<()> {
        Err(TransportError::Unsupported(
            "graphics MUX unavailable".into(),
        ))
    }

    /// Read the live EC performance register (`EC_RAM[0x01D9]`) if exposed.
    ///
    /// Returns `Ok(None)` when the backend or firmware does not expose H2RAM
    /// readback.
    fn read_ec_perf_reg(&self) -> TransportResult<Option<EcPerfReg>> {
        Ok(None)
    }

    /// Read `len` bytes from AppSettings `page` at `offset`.
    fn read_app_settings(&self, page: u8, offset: u16, len: u16) -> TransportResult<Vec<u8>>;

    /// Write `data` to AppSettings `page` at `offset`.
    fn write_app_settings(&self, page: u8, offset: u16, data: &[u8]) -> TransportResult<()>;

    /// Identify the backend.
    fn kind(&self) -> TransportKind;

    /// Whether this transport can perform write operations at all.
    ///
    /// Callers should surface this to the user rather than letting a write fail
    /// unexpectedly.
    fn writable(&self) -> bool {
        false
    }

    /// Read the fan and performance modes currently in effect, when the backend
    /// can report them.
    ///
    /// Returns `(fan_mode, perf_mode)` as `121/1` and `121/25` values. A
    /// transport that cannot observe the current mode returns `(None, None)`,
    /// which is honest: the firmware does not always expose it, and callers must
    /// not guess.
    fn current_modes(&self) -> TransportResult<(Option<u8>, Option<u8>)> {
        Ok((None, None))
    }
}
