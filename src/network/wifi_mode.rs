//! Windows' Wi-Fi "media streaming mode"
//!
//! Windows can be told that an application is streaming media over a Wi-Fi interface
//! (`WlanSetInterface` with `wlan_intf_opcode_media_streaming_mode`). The Wi-Fi driver then
//! stops scanning for other access points in the background and keeps the connection steady,
//! which is what stalls a stream of small audio packets for tens of milliseconds on an
//! otherwise idle link.
//!
//! The mode lasts only as long as the handle that set it stays open, so it is held by a
//! [`MediaStreamingMode`] for the length of a session and let go of when that value is dropped.
//! On other systems there is nothing to set and [`MediaStreamingMode::enter`] returns `None`.

/// The Wi-Fi interfaces held in media streaming mode, for as long as this value lives
pub struct MediaStreamingMode {
    #[cfg(windows)]
    handle: windows_impl::Handle,
}

impl MediaStreamingMode {
    /// Puts every Wi-Fi interface into media streaming mode. `None` where the system has no such
    /// mode, or no Wi-Fi interface took it (the reason is logged): the session goes on without.
    pub fn enter() -> Option<Self> {
        #[cfg(windows)]
        {
            windows_impl::enter().map(|handle| Self { handle })
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// How many interfaces the mode was set on
    pub fn interfaces(&self) -> usize {
        #[cfg(windows)]
        {
            self.handle.interfaces
        }
        #[cfg(not(windows))]
        {
            0
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use tracing::{info, warn};
    use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
    use windows::Win32::NetworkManagement::WiFi::{
        wlan_intf_opcode_media_streaming_mode, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory,
        WlanOpenHandle, WlanSetInterface, WLAN_INTERFACE_INFO_LIST,
    };

    /// Client version 2 is the one of Windows Vista and later
    const CLIENT_VERSION: u32 = 2;

    pub struct Handle {
        handle: HANDLE,
        pub interfaces: usize,
    }

    // A WLAN client handle is a plain token the API takes from any thread.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle came from `WlanOpenHandle` and is closed here only
            let status = unsafe { WlanCloseHandle(self.handle, None) };
            if status == ERROR_SUCCESS.0 {
                info!("Wi-Fi media streaming mode released");
            } else {
                warn!("Wi-Fi handle did not close (error {status})");
            }
        }
    }

    pub fn enter() -> Option<Handle> {
        let mut negotiated = 0u32;
        let mut handle = HANDLE::default();
        // SAFETY: both out-pointers are to live locals
        let status = unsafe { WlanOpenHandle(CLIENT_VERSION, None, &mut negotiated, &mut handle) };
        if status != ERROR_SUCCESS.0 {
            // 1062 (the WLAN AutoConfig service is not running) is what a PC without Wi-Fi gives
            info!("Wi-Fi media streaming mode not set: the WLAN service did not open (error {status})");
            return None;
        }
        let mut held = Handle {
            handle,
            interfaces: 0,
        };

        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        // SAFETY: `handle` is open and `list` is an out-pointer to a live local
        let status = unsafe { WlanEnumInterfaces(handle, None, &mut list) };
        if status != ERROR_SUCCESS.0 || list.is_null() {
            warn!("Wi-Fi media streaming mode not set: the interfaces could not be listed (error {status})");
            return None;
        }
        // SAFETY: `list` holds `dwNumberOfItems` entries, as the API lays them out, and is
        // freed with `WlanFreeMemory` once their GUIDs are copied out
        let guids: Vec<_> = unsafe {
            let count = (*list).dwNumberOfItems as usize;
            let first = (*list).InterfaceInfo.as_ptr();
            let guids = (0..count)
                .map(|i| (*first.add(i)).InterfaceGuid)
                .collect();
            WlanFreeMemory(list as *const _);
            guids
        };

        // A BOOL: nonzero is on
        let on: i32 = 1;
        for guid in &guids {
            // SAFETY: `guid` and `on` outlive the call, and the size given is that of `on`
            let status = unsafe {
                WlanSetInterface(
                    handle,
                    guid,
                    wlan_intf_opcode_media_streaming_mode,
                    std::mem::size_of::<i32>() as u32,
                    &on as *const i32 as *const _,
                    None,
                )
            };
            if status == ERROR_SUCCESS.0 {
                held.interfaces += 1;
            } else {
                warn!("Wi-Fi media streaming mode was refused by an interface (error {status})");
            }
        }
        if held.interfaces == 0 {
            // Dropping `held` closes the handle
            return None;
        }
        info!(
            "Wi-Fi media streaming mode is on for {} of {} interface(s)",
            held.interfaces,
            guids.len()
        );
        Some(held)
    }
}
