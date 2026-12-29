//! What each side can do. Both send a list of bytes with a meaning for each place.

/// The newest field version this driver knows, of Oracle 23.4.
const FIELD_VERSION: u8 = 24;

/// What a server of some version sends or expects.
#[derive(Clone, Copy, Debug)]
pub struct Capabilities {
    field_version: u8,
    /// Whether `NCHAR` is UTF-16, and not UTF-8.
    pub national_utf16: bool,
}

impl Capabilities {
    pub fn new(server: &[u8], national_charset: u16) -> Self {
        let server = server.get(7).copied().unwrap_or_default();
        Capabilities {
            field_version: server.min(FIELD_VERSION),
            national_utf16: national_charset == 2000,
        }
    }

    pub fn since_12_2(&self) -> bool {
        self.field_version >= 8
    }

    pub fn since_12_2_1(&self) -> bool {
        self.field_version >= 9
    }

    pub fn since_20(&self) -> bool {
        self.field_version >= 14
    }

    /// Since 23.1.
    pub fn domains(&self) -> bool {
        self.field_version >= 17
    }

    /// Every call has the number of a pipeline in it, which is 0 here.
    pub fn pipelines(&self) -> bool {
        self.field_version >= 18
    }

    pub fn annotations(&self) -> bool {
        self.field_version >= 20
    }

    /// Since 23.4.
    pub fn vectors(&self) -> bool {
        self.field_version >= 24
    }

    /// The list for the time of compiling.
    pub fn compile_time(&self) -> [u8; 53] {
        let mut caps = [0; 53];
        for (place, value) in [
            // The version of SQL.
            (0, 6),
            // Ways to log in: O5LOGON, O7LOGON, long identifiers and long passwords.
            (4, 0x08 | 0x02 | 0x20 | 0x40 | 0x80),
            (7, self.field_version),
            // The server converts what a query defines.
            (8, 1),
            (9, 1),
            // Bit vectors, the status at the end of a call, and indicators.
            (15, 0x20 | 0x01 | 0x08),
            (16, 0x10 | 0x80),
            (17, 3),
            (18, 7),
            (19, 3),
            (21, 1),
            // LOBs: 8 byte sizes, encodings, prefetched data and lengths, temporary sizes.
            (23, 0x01 | 0x02 | 0x04 | 0x40 | 0x08 | 0x80),
            (26, 0x04),
            (27, 1),
            (34, 12),
            // Large chunks. A block that returns the rows of a cursor is an error of its own.
            (37, 0x20 | 0x80 | 0x08),
            (39, 8),
            (40, 0x04 | 0x40),
            (42, 0x01 | 0x04),
        ] {
            caps[place] = value;
        }
        caps
    }

    /// The list for the time of running: values of 32 KB, and no copying.
    pub const RUN_TIME: [u8; 11] = [2, 0, 0, 0, 0, 0, 0x01 | 0x04, 0, 0, 0, 0];
}
