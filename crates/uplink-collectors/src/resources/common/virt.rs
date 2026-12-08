//! Virtual machine detection from the firmware's system identity (SMBIOS
//! system manufacturer and product, `sys_vendor` and `product_name` in Linux
//! DMI). The CPUID hypervisor bit is deliberately not used: Windows sets it on
//! bare metal too when virtualization-based security or Hyper-V is enabled.

use std::fmt;

/// Start of [`VirtualMachine::no_sensor_reason`]; the app recognises the
/// reason by it.
pub const VIRTUAL_MACHINE_REASON_PREFIX: &str = "This PC is a virtual machine";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualMachine {
    Qemu,
    Kvm,
    VMware,
    VirtualBox,
    HyperV,
    Xen,
    Parallels,
    AmazonEc2,
    GoogleCompute,
}

impl VirtualMachine {
    /// The hypervisor a system identity belongs to, `None` for physical
    /// hardware. Matching is case-insensitive.
    pub fn detect(manufacturer: &str, product: &str) -> Option<Self> {
        let manufacturer = manufacturer.trim().to_lowercase();
        let product = product.trim().to_lowercase();
        let either = |needle: &str| manufacturer.contains(needle) || product.contains(needle);

        if either("qemu") {
            Some(Self::Qemu)
        } else if product == "kvm" || manufacturer == "kvm" {
            Some(Self::Kvm)
        } else if either("vmware") {
            Some(Self::VMware)
        } else if either("innotek") || product.contains("virtualbox") {
            Some(Self::VirtualBox)
        } else if manufacturer.starts_with("microsoft") && product == "virtual machine" {
            Some(Self::HyperV)
        } else if either("parallels") {
            Some(Self::Parallels)
        } else if either("amazon ec2") {
            Some(Self::AmazonEc2)
        } else if manufacturer.starts_with("google") && product.contains("google compute engine") {
            Some(Self::GoogleCompute)
        } else if manufacturer == "xen" || product == "hvm domu" {
            Some(Self::Xen)
        } else {
            None
        }
    }

    /// Display name of the hypervisor or cloud.
    pub fn vendor(self) -> &'static str {
        match self {
            Self::Qemu => "QEMU",
            Self::Kvm => "KVM",
            Self::VMware => "VMware",
            Self::VirtualBox => "VirtualBox",
            Self::HyperV => "Microsoft Hyper-V",
            Self::Xen => "Xen",
            Self::Parallels => "Parallels",
            Self::AmazonEc2 => "Amazon EC2",
            Self::GoogleCompute => "Google Compute Engine",
        }
    }

    /// Why no CPU temperature will ever appear on this machine.
    pub fn no_sensor_reason(self) -> String {
        format!(
            "{VIRTUAL_MACHINE_REASON_PREFIX} ({}); virtual machines do not pass the host's \
             temperature sensors through",
            self.vendor()
        )
    }
}

impl fmt::Display for VirtualMachine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.vendor())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_known_marker_is_detected() {
        let cases = [
            (
                "QEMU",
                "Standard PC (Q35 + ICH9, 2009)",
                VirtualMachine::Qemu,
            ),
            ("Red Hat", "KVM", VirtualMachine::Kvm),
            ("VMware, Inc.", "VMware7,1", VirtualMachine::VMware),
            ("innotek GmbH", "VirtualBox", VirtualMachine::VirtualBox),
            (
                "Microsoft Corporation",
                "Virtual Machine",
                VirtualMachine::HyperV,
            ),
            ("Xen", "HVM domU", VirtualMachine::Xen),
            (
                "Parallels International GmbH.",
                "Parallels Virtual Platform",
                VirtualMachine::Parallels,
            ),
            ("Amazon EC2", "m5.large", VirtualMachine::AmazonEc2),
            (
                "Google",
                "Google Compute Engine",
                VirtualMachine::GoogleCompute,
            ),
        ];
        for (manufacturer, product, expected) in cases {
            assert_eq!(
                VirtualMachine::detect(manufacturer, product),
                Some(expected),
                "{manufacturer} / {product}"
            );
        }
    }

    #[test]
    fn physical_hardware_is_not_detected() {
        assert_eq!(VirtualMachine::detect("Dell Inc.", "OptiPlex 7090"), None);
        assert_eq!(
            VirtualMachine::detect("Microsoft Corporation", "Surface Laptop 5"),
            None
        );
        assert_eq!(VirtualMachine::detect("", ""), None);
    }

    #[test]
    fn matching_ignores_case_and_padding() {
        assert_eq!(
            VirtualMachine::detect("  vmware, inc. ", "VMWARE7,1"),
            Some(VirtualMachine::VMware)
        );
        assert_eq!(
            VirtualMachine::detect("microsoft corporation", "VIRTUAL MACHINE"),
            Some(VirtualMachine::HyperV)
        );
    }

    #[test]
    fn the_reason_names_the_vendor() {
        let reason = VirtualMachine::Qemu.no_sensor_reason();
        assert!(reason.starts_with(VIRTUAL_MACHINE_REASON_PREFIX));
        assert!(reason.contains("(QEMU)"));
    }
}
