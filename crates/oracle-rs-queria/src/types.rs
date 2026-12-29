//! The table of data types that both sides exchange when connecting. It comes from
//! python-oracledb, by way of oracle-rs; see the file `NOTICE`.

use crate::buffer::Output;

/// The numbers of the types this driver knows, from the first to the last of each run.
const TYPES: &[(u16, u16)] = &[
    (1, 12),
    (15, 15),
    (23, 33),
    (39, 41),
    (68, 68),
    (91, 91),
    (94, 97),
    (100, 102),
    (104, 104),
    (106, 106),
    (108, 117),
    (119, 120),
    (127, 127),
    (146, 146),
    (152, 156),
    (172, 172),
    (178, 190),
    (195, 198),
    (208, 208),
    (231, 233),
    (241, 241),
    (252, 252),
    (290, 294),
    (298, 313),
    (315, 323),
    (327, 329),
    (331, 331),
    (333, 346),
    (348, 349),
    (354, 355),
    (359, 359),
    (363, 363),
    (380, 391),
    (393, 401),
    (404, 407),
    (413, 427),
    (429, 433),
    (449, 450),
    (454, 463),
    (466, 486),
    (490, 496),
    (498, 502),
    (509, 510),
    (513, 514),
    (516, 543),
    (560, 560),
    (563, 565),
    (572, 576),
    (578, 585),
    (590, 605),
    (611, 616),
    (622, 632),
    (636, 640),
    (646, 647),
    (652, 652),
    (660, 661),
    (663, 663),
    (665, 665),
];

/// The type that values of another one are sent as.
fn sent_as(ty: u16) -> u16 {
    match ty {
        3 | 4 | 6 | 7 | 68 | 91 | 152..=154 | 172 => 2,
        5 | 9 | 15 | 94 | 155 => 1,
        95 => 23,
        97 => 96,
        104 => 11,
        108 | 241 => 109,
        110 => 111,
        116 => 102,
        156 | 184 => 12,
        195..=197 => ty - 83,
        232 => 231,
        other => other,
    }
}

pub fn write(out: &mut Output) {
    /// Numbers and dates in Oracle's own form.
    const NATIVE: u16 = 10;
    const UNIVERSAL: u16 = 1;
    for ty in TYPES.iter().flat_map(|(first, last)| *first..=*last) {
        let sent_as = sent_as(ty);
        out.u16(ty);
        out.u16(sent_as);
        out.u16(if matches!(sent_as, 2 | 12 | 27) { NATIVE } else { UNIVERSAL });
        out.u16(0);
    }
    out.u16(0);
}
