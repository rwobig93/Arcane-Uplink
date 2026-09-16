//! CPU vendor/family identification via CPUID, used to pick the PawnIO module
//! and register path. Decoding is pure so it is tested against recorded
//! CPUID register values.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuVendor {
    Intel,
    Amd,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuIdentity {
    pub vendor: CpuVendor,
    pub family: u32,
    pub model: u32,
    pub brand: String,
    /// CPUID leaf 6 EAX bit 0 - Intel digital thermal sensor.
    pub digital_thermal_sensor: bool,
    /// CPUID leaf 6 EAX bit 6 - Intel package thermal management.
    pub package_thermal: bool,
}

impl CpuIdentity {
    /// `None` on architectures without CPUID (e.g. Windows on ARM).
    #[cfg(target_arch = "x86_64")]
    pub fn detect() -> Option<Self> {
        use std::arch::x86_64::__cpuid;

        let leaf0 = __cpuid(0);
        let leaf1 = __cpuid(1);
        let leaf6 = if leaf0.eax >= 6 { __cpuid(6).eax } else { 0 };
        let brand = if __cpuid(0x8000_0000).eax >= 0x8000_0004 {
            let leaves = [0x8000_0002u32, 0x8000_0003, 0x8000_0004].map(|leaf| {
                let r = __cpuid(leaf);
                [r.eax, r.ebx, r.ecx, r.edx]
            });
            decode_brand(&leaves)
        } else {
            String::new()
        };
        let (family, model) = decode_family_model(leaf1.eax);
        Some(Self {
            vendor: decode_vendor(leaf0.ebx, leaf0.edx, leaf0.ecx),
            family,
            model,
            brand,
            digital_thermal_sensor: leaf6 & 1 != 0,
            package_thermal: leaf6 & (1 << 6) != 0,
        })
    }

    #[cfg(not(target_arch = "x86_64"))]
    pub fn detect() -> Option<Self> {
        None
    }
}

/// Vendor string from CPUID leaf 0 (`EBX`, `EDX`, `ECX` order).
pub fn decode_vendor(ebx: u32, edx: u32, ecx: u32) -> CpuVendor {
    let mut bytes = Vec::with_capacity(12);
    for register in [ebx, edx, ecx] {
        bytes.extend_from_slice(&register.to_le_bytes());
    }
    match String::from_utf8_lossy(&bytes).as_ref() {
        "GenuineIntel" => CpuVendor::Intel,
        "AuthenticAMD" => CpuVendor::Amd,
        other => CpuVendor::Other(other.to_string()),
    }
}

/// Display family/model from CPUID leaf 1 `EAX`, with the extended fields
/// applied as specified by both Intel and AMD.
pub fn decode_family_model(eax: u32) -> (u32, u32) {
    let base_family = (eax >> 8) & 0xF;
    let base_model = (eax >> 4) & 0xF;
    let ext_family = (eax >> 20) & 0xFF;
    let ext_model = (eax >> 16) & 0xF;
    let family = if base_family == 0xF {
        base_family + ext_family
    } else {
        base_family
    };
    let model = if base_family == 0xF || base_family == 0x6 {
        (ext_model << 4) | base_model
    } else {
        base_model
    };
    (family, model)
}

/// Brand string from leaves `0x8000_0002..=0x8000_0004` (`EAX, EBX, ECX, EDX`).
pub fn decode_brand(leaves: &[[u32; 4]; 3]) -> String {
    let bytes: Vec<u8> = leaves
        .iter()
        .flatten()
        .flat_map(|register| register.to_le_bytes())
        .collect();
    String::from_utf8_lossy(&bytes)
        .trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le_words(text: &str) -> Vec<u32> {
        let mut bytes = text.as_bytes().to_vec();
        bytes.resize(bytes.len().div_ceil(4) * 4, 0);
        bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    #[test]
    fn decodes_vendor_strings() {
        // "Genu" "ineI" "ntel" -> EBX, EDX, ECX.
        let w = le_words("GenuineIntel");
        assert_eq!(decode_vendor(w[0], w[1], w[2]), CpuVendor::Intel);
        let w = le_words("AuthenticAMD");
        assert_eq!(decode_vendor(w[0], w[1], w[2]), CpuVendor::Amd);
        let w = le_words("HygonGenuine");
        assert!(matches!(
            decode_vendor(w[0], w[1], w[2]),
            CpuVendor::Other(_)
        ));
    }

    #[test]
    fn decodes_family_and_model() {
        // Intel Core i7-8700 (Coffee Lake): family 6, model 0x9E.
        assert_eq!(decode_family_model(0x0009_06EA), (6, 0x9E));
        // AMD Ryzen 7 5800X (Zen 3): family 0x19, model 0x21.
        assert_eq!(decode_family_model(0x00A2_0F10), (0x19, 0x21));
        // AMD Ryzen 7 1700X (Zen): family 0x17, model 0x01.
        assert_eq!(decode_family_model(0x0080_0F11), (0x17, 0x01));
    }

    #[test]
    fn decodes_brand_string() {
        let mut words = le_words("AMD Ryzen 7 1700X Eight-Core Processor");
        words.resize(12, 0);
        let leaves = [
            [words[0], words[1], words[2], words[3]],
            [words[4], words[5], words[6], words[7]],
            [words[8], words[9], words[10], words[11]],
        ];
        assert_eq!(
            decode_brand(&leaves),
            "AMD Ryzen 7 1700X Eight-Core Processor"
        );
    }
}
