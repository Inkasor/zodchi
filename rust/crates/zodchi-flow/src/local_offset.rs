#[cfg(unix)]
#[allow(clippy::useless_conversion)]
pub(crate) fn offset_at(instant_ms: i64) -> Option<i32> {
    let seconds: libc::time_t = instant_ms.div_euclid(1000).try_into().ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: local points to writable storage and seconds is a valid time_t.
    let result = unsafe { libc::localtime_r(&seconds, local.as_mut_ptr()) };
    if result.is_null() {
        return None;
    }
    // SAFETY: localtime_r initialized the value on success.
    i32::try_from(unsafe { local.assume_init() }.tm_gmtoff).ok()
}

#[cfg(windows)]
pub(crate) fn offset_at(instant_ms: i64) -> Option<i32> {
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToSystemTime(file: *const FileTime, system: *mut SystemTime) -> i32;
        fn SystemTimeToFileTime(system: *const SystemTime, file: *mut FileTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(
            zone: *const std::ffi::c_void,
            utc: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
    }
    let ticks = u64::try_from((i128::from(instant_ms) + 11_644_473_600_000) * 10_000).ok()?;
    let file = FileTime {
        low: ticks as u32,
        high: (ticks >> 32) as u32,
    };
    let mut utc = std::mem::MaybeUninit::<SystemTime>::uninit();
    let mut local = std::mem::MaybeUninit::<SystemTime>::uninit();
    let mut local_file = std::mem::MaybeUninit::<FileTime>::uninit();
    // SAFETY: the Windows APIs initialize each output before the next call uses it.
    unsafe {
        if FileTimeToSystemTime(&file, utc.as_mut_ptr()) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), utc.as_ptr(), local.as_mut_ptr())
                == 0
            || SystemTimeToFileTime(local.as_ptr(), local_file.as_mut_ptr()) == 0
        {
            return None;
        }
        let value = local_file.assume_init();
        let local_ticks = (u64::from(value.high) << 32) | u64::from(value.low);
        i32::try_from((i128::from(local_ticks) - i128::from(ticks)) / 10_000_000).ok()
    }
}
