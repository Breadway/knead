//! HDR colour: the panel's description, the HDR10 output metadata, and the
//! conversions between SDR sRGB, linear BT.2020 light and PQ code values.

/// The white of ordinary windows in an HDR picture, in cd/m². HDR10 uses 203.
pub const WHITE_NITS: f64 = 203.0;
/// PQ code 1.0 is this many cd/m².
pub const PEAK_NITS: f64 = 10_000.0;

/// What an HDR screen says it can show, from its EDID.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HdrDisplay {
    pub max_nits: f64,
    pub fall_nits: f64,
    pub min_nits: f64,
}

/// How a surface's pixels count colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColourSpace {
    /// sRGB primaries and transfer, as ordinary windows use.
    #[default]
    Srgb,
    /// BT.2020 primaries with the PQ transfer, in absolute cd/m².
    Hdr10,
    /// Linear BT.2020 light where 1.0 is 10,000 cd/m². Only inside Knead.
    Linear,
}

/// To BT.2087, linear sRGB to linear BT.2020.
pub const SRGB_TO_2020: [[f64; 3]; 3] = [
    [0.6274, 0.3293, 0.0433],
    [0.0691, 0.9195, 0.0114],
    [0.0164, 0.0880, 0.8956],
];

pub fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
pub fn linear_to_srgb(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// ST 2084: linear light relative to 10,000 cd/m² (0 to 1) to PQ code.
#[cfg(test)]
pub fn linear_to_pq(l: f64) -> f64 {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 32.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 128.0;
    const C3: f64 = 2392.0 / 128.0;
    let l = l.clamp(0.0, 1.0);
    let p = l.powf(M1);
    ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
}

/// PQ code to linear light relative to 10,000 cd/m².
#[cfg(test)]
pub fn pq_to_linear(e: f64) -> f64 {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 32.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 128.0;
    const C3: f64 = 2392.0 / 128.0;
    let e = e.clamp(0.0, 1.0);
    let p = e.powf(1.0 / M2);
    let num = (p - C1).max(0.0);
    let den = C2 - C3 * p;
    if den <= 0.0 {
        return 1.0;
    }
    (num / den).powf(1.0 / M1)
}

/// A colour that ordinary sRGB windows show, as linear BT.2020 light where
/// 1.0 is 10,000 cd/m². Values are not premultiplied.
pub fn srgb_to_hdr_linear(rgb: [f64; 3]) -> [f64; 3] {
    let lin = rgb.map(srgb_to_linear);
    let m = SRGB_TO_2020;
    let out = [
        m[0][0] * lin[0] + m[0][1] * lin[1] + m[0][2] * lin[2],
        m[1][0] * lin[0] + m[1][1] * lin[1] + m[1][2] * lin[2],
        m[2][0] * lin[0] + m[2][1] * lin[1] + m[2][2] * lin[2],
    ];
    out.map(|v| v * WHITE_NITS / PEAK_NITS)
}

/// The HDR10 static metadata the kernel takes as `HDR_OUTPUT_METADATA`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdrOutputMetadata {
    /// Static metadata type 1, the only one in the kernel's struct.
    pub metadata_type: u32,
    /// EOTF: 2 is SMPTE ST 2084.
    pub eotf: u8,
    /// Static metadata descriptor id: 1.
    pub infoframe_metadata_type: u8,
    /// BT.2020 primaries, in units of 0.00002.
    pub display_primaries: [[u16; 2]; 3],
    /// D65 white, in units of 0.00002.
    pub white_point: [u16; 2],
    /// In cd/m².
    pub max_display_mastering_luminance: u16,
    /// In units of 0.0001 cd/m².
    pub min_display_mastering_luminance: u16,
    /// In cd/m².
    pub max_cll: u16,
    /// In cd/m².
    pub max_fall: u16,
}

impl HdrOutputMetadata {
    /// The stream is BT.2020 with PQ, and the display's own limits are what
    /// it can show. Values are in the units the kernel's struct uses.
    pub fn hdr10(display: HdrDisplay) -> Self {
        let to_unit = |v: f64| (v.clamp(0.0, 1.0) * 50_000.0).round() as u16;
        Self {
            metadata_type: 1,
            eotf: 2,
            infoframe_metadata_type: 1,
            display_primaries: [
                [to_unit(0.708), to_unit(0.292)],
                [to_unit(0.170), to_unit(0.797)],
                [to_unit(0.131), to_unit(0.046)],
            ],
            white_point: [to_unit(0.3127), to_unit(0.3290)],
            max_display_mastering_luminance: display.max_nits.round().clamp(1.0, 65535.0) as u16,
            min_display_mastering_luminance: (display.min_nits * 10_000.0)
                .round()
                .clamp(1.0, 65535.0) as u16,
            max_cll: display.max_nits.round().clamp(1.0, 65535.0) as u16,
            max_fall: display.fall_nits.round().clamp(1.0, 65535.0) as u16,
        }
    }

    pub fn bytes(&self) -> [u8; 32] {
        // SAFETY: this is a plain C struct of integers and arrays with no
        // pointers, and all 32 bytes are part of it.
        unsafe { std::mem::transmute(*self) }
    }
}

fn block_luminance(code: u8, step: f64) -> f64 {
    step * 2.0_f64.powf(f64::from(code) / 32.0)
}

/// What the EDID says about HDR, if it has an HDR static metadata block for
/// PQ on BT.2020.
pub fn parse_edid_hdr(edid: &[u8]) -> Option<HdrDisplay> {
    if edid.len() < 128 || edid[126] == 0 {
        return None;
    }
    let mut bt2020 = false;
    let mut found = None;
    for block in (1..=usize::from(edid[126])).take(edid.len() / 128) {
        let ext = &edid[block * 128..block * 128 + 128];
        if ext[0] != 0x02 || ext[1] < 3 {
            continue;
        }
        let end = usize::from(ext[2]).clamp(4, 127);
        let mut at = 4;
        while at < end {
            let header = ext[at];
            let tag = header >> 5;
            let len = usize::from(header & 0x1f);
            if at + 1 + len > 128 {
                break;
            }
            let data = &ext[at + 1..at + 1 + len];
            if tag == 7 && !data.is_empty() {
                match data[0] {
                    0x05 if data.len() >= 2 => bt2020 |= data[1] & 0x80 != 0,
                    0x06 if data.len() >= 6 => {
                        let eotfs = data[1];
                        // SMPTE ST 2084, the transfer HDR10 uses.
                        if eotfs & (1 << 2) != 0 {
                            let max = block_luminance(data[3], 50.0);
                            let fall = block_luminance(data[4], 50.0);
                            let min = block_luminance(data[5], 0.0005);
                            found = Some(HdrDisplay {
                                max_nits: max.max(1.0),
                                fall_nits: if fall > 0.0 { fall } else { max.max(1.0) },
                                min_nits: if min > 0.0 { min } else { 0.0005 },
                            });
                        }
                    }
                    _ => {}
                }
            }
            at += 1 + len;
        }
    }
    found.filter(|_| bt2020)
}

/// A clear colour in premultiplied sRGB, as linear BT.2020 light.
pub fn clear_to_hdr(clear: [f32; 4]) -> [f32; 4] {
    let a = f64::from(clear[3]).max(1e-6);
    let rgb = [
        f64::from(clear[0]) / a,
        f64::from(clear[1]) / a,
        f64::from(clear[2]) / a,
    ];
    let lin = srgb_to_hdr_linear(rgb);
    [
        (lin[0] * a) as f32,
        (lin[1] * a) as f32,
        (lin[2] * a) as f32,
        clear[3],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, by: f64) {
        assert!((a - b).abs() <= by, "{a} is not {b}");
    }

    #[test]
    fn transfers() {
        close(srgb_to_linear(0.5), 0.214_041_1, 1e-6);
        close(linear_to_srgb(0.214_041_1), 0.5, 1e-6);
        close(linear_to_pq(1.0), 1.0, 1e-6);
        close(linear_to_pq(0.0), 0.0, 1e-5);
        close(pq_to_linear(linear_to_pq(33.0 / 10_000.0)), 0.0033, 1e-6);
    }

    #[test]
    fn white_is_203_nits_in_pq() {
        let lin = srgb_to_hdr_linear([1.0, 1.0, 1.0]);
        for c in lin {
            close(c * PEAK_NITS, WHITE_NITS, 0.01);
        }
        let code = linear_to_pq(lin[0]);
        // 203 cd/m² is about 58% in PQ.
        close(code, 0.5807, 0.002);
    }

    #[test]
    fn metadata_layout_matches_the_kernel() {
        let m = HdrOutputMetadata::hdr10(HdrDisplay {
            max_nits: 616.884,
            fall_nits: 400.0,
            min_nits: 0.005,
        });
        assert_eq!(std::mem::size_of::<HdrOutputMetadata>(), 32);
        let bytes = m.bytes();
        assert_eq!(bytes[0], 1);
        assert_eq!(bytes[4], 2);
        assert_eq!(bytes[5], 1);
        assert_eq!(u16::from_le_bytes([bytes[6], bytes[7]]), 35_400);
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 617);
        assert_eq!(u16::from_le_bytes([bytes[24], bytes[25]]), 50);
    }

    #[test]
    fn laptop_panel_edid_is_hdr() {
        let edid = std::fs::read("/sys/class/drm/card1-eDP-1/edid");
        let Ok(edid) = edid else { return };
        let hdr = parse_edid_hdr(&edid).expect("the laptop panel is HDR");
        close(hdr.max_nits, 616.884, 1.0);
        close(hdr.fall_nits, 400.0, 1.0);
    }
}
