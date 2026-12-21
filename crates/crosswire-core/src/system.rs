//! Facts about the PC Crosswire runs on that change what the interface suggests.

use windows::core::HSTRING;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

/// Where the firmware describes the machine. Hypervisors fill these values with their own names.
const BIOS_KEY: &str = r"HARDWARE\DESCRIPTION\System\BIOS";

/// Name of the virtualisation Crosswire is running in (e.g. "Hyper-V", "a Citrix session"), or `None` on a
/// physical PC. Only used to suggest a set-up: a VM usually borrows the devices of the PC it runs on.
pub fn virtual_machine() -> Option<String> {
    // A Citrix or Remote Desktop session is remote whatever the hardware below it is.
    let session = std::env::var("SESSIONNAME").unwrap_or_default();
    if let Some(remote) = remote_session(&session) {
        return Some(remote.into());
    }
    let manufacturer = bios_value("SystemManufacturer").unwrap_or_default();
    let product = bios_value("SystemProductName").unwrap_or_default();
    hypervisor(&manufacturer, &product).map(str::to_string)
}

fn remote_session(session_name: &str) -> Option<&'static str> {
    let s = session_name.to_ascii_uppercase();
    if s.starts_with("ICA-") {
        Some("a Citrix session")
    } else if s.starts_with("RDP-") {
        Some("a Remote Desktop session")
    } else {
        None
    }
}

/// The hypervisor named by the firmware strings, if any.
fn hypervisor(manufacturer: &str, product: &str) -> Option<&'static str> {
    let m = manufacturer.to_ascii_lowercase();
    let p = product.to_ascii_lowercase();
    if m.contains("microsoft") && p.contains("virtual machine") {
        Some("Hyper-V")
    } else if m.contains("vmware") || p.contains("vmware") {
        Some("VMware")
    } else if m.contains("innotek") || p.contains("virtualbox") {
        Some("VirtualBox")
    } else if m.contains("parallels") || p.contains("parallels") {
        Some("Parallels")
    } else if m.contains("xen") || p.contains("hvm domu") {
        Some("Xen or Citrix Hypervisor")
    } else if m.contains("qemu") || p.contains("kvm") || p.contains("qemu") {
        Some("QEMU/KVM")
    } else if m.contains("amazon ec2") || p.contains("google compute engine") {
        Some("a cloud VM")
    } else {
        None
    }
}

fn bios_value(name: &str) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: the buffer and its byte length describe valid writable memory.
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(BIOS_KEY),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r.is_err() {
        return None;
    }
    let chars = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..chars]);
    Some(s.trim_end_matches('\0').trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_common_hypervisors() {
        assert_eq!(hypervisor("Microsoft Corporation", "Virtual Machine"), Some("Hyper-V"));
        assert_eq!(hypervisor("VMware, Inc.", "VMware20,1"), Some("VMware"));
        assert_eq!(hypervisor("innotek GmbH", "VirtualBox"), Some("VirtualBox"));
        assert_eq!(hypervisor("Xen", "HVM domU"), Some("Xen or Citrix Hypervisor"));
        assert_eq!(hypervisor("QEMU", "Standard PC (Q35 + ICH9, 2009)"), Some("QEMU/KVM"));
        // A Surface is made by Microsoft but is not a VM.
        assert_eq!(hypervisor("Microsoft Corporation", "Surface Laptop 5"), None);
        assert_eq!(hypervisor("ASRock", "B650 PG Lightning"), None);
    }

    #[test]
    fn notices_remote_sessions() {
        assert_eq!(remote_session("ICA-CGP#0"), Some("a Citrix session"));
        assert_eq!(remote_session("RDP-Tcp#3"), Some("a Remote Desktop session"));
        assert_eq!(remote_session("Console"), None);
    }

    #[test]
    fn reads_the_firmware_strings() {
        // Every Windows PC has these values; the content depends on the machine.
        assert!(bios_value("SystemManufacturer").is_some());
    }
}
