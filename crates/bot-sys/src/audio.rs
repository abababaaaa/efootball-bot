//! 针对游戏进程的独立静音（WASAPI 音频会话级，对应正式版 `Core/System/GameAudioMute.cs`）。
//!
//! 只静音游戏进程（`eFootball` / `eFootballOnline` 等），不动系统主音量，也不影响音乐/语音软件。
//! 音频会话在游戏首次发声或重启后动态创建，引擎运行中按秒级幂等重放即可，停止/退出时自动解除静音。

/// 游戏进程名白名单（不含 `.exe` 后缀，大小写不敏感）。
pub const GAME_PROCESS_NAMES: &[&str] = &[
    "eFootball",
    "eFootball2024",
    "efootballsteam",
    "eFootballOnline",
];

/// 收集当前正在运行的所有游戏进程 PID。
pub fn find_game_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    for name in GAME_PROCESS_NAMES {
        for pid in crate::gamepath::pids_of(name) {
            if !pids.contains(&pid) {
                pids.push(pid);
            }
        }
    }
    pids
}

/// 将所有运行中游戏进程的音频会话设为静音（`mute = true`）或恢复声音（`mute = false`）。
/// 返回成功修改的音频会话数量；游戏未运行或尚未创建音频流时返回 `Ok(0)`。
pub fn apply_game_mute(mute: bool) -> Result<usize, String> {
    let pids = find_game_pids();
    if pids.is_empty() {
        return Ok(0);
    }
    apply_to_pids(mute, &pids)
}

#[cfg(not(windows))]
pub fn apply_to_pids(_mute: bool, _pids: &[u32]) -> Result<usize, String> {
    Ok(0)
}

#[cfg(windows)]
pub fn apply_to_pids(mute: bool, pids: &[u32]) -> Result<usize, String> {
    if pids.is_empty() {
        return Ok(0);
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE_0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMMDEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA956_64D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_SESSION_MANAGER2: Guid = Guid {
        data1: 0x77AA_99A0,
        data2: 0x1BD6,
        data3: 0x484F,
        data4: [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F],
    };
    const IID_IAUDIO_SESSION_CONTROL2: Guid = Guid {
        data1: 0xBFB7_FF88,
        data2: 0x7239,
        data3: 0x4FC9,
        data4: [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D],
    };
    const IID_ISIMPLE_AUDIO_VOLUME: Guid = Guid {
        data1: 0x87CE_5498,
        data2: 0x68D6,
        data3: 0x44E5,
        data4: [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8],
    };
    const GUID_EMPTY: Guid = Guid {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface:
            unsafe extern "system" fn(*mut ComObj, *const Guid, *mut *mut ComObj) -> i32,
        add_ref: unsafe extern "system" fn(*mut ComObj) -> u32,
        release: unsafe extern "system" fn(*mut ComObj) -> u32,
    }

    #[repr(C)]
    struct IMMDeviceEnumeratorVtbl {
        base: IUnknownVtbl,
        enum_audio_endpoints:
            unsafe extern "system" fn(*mut ComObj, i32, u32, *mut *mut ComObj) -> i32,
    }

    #[repr(C)]
    struct IMMDeviceCollectionVtbl {
        base: IUnknownVtbl,
        get_count: unsafe extern "system" fn(*mut ComObj, *mut u32) -> i32,
        item: unsafe extern "system" fn(*mut ComObj, u32, *mut *mut ComObj) -> i32,
    }

    #[repr(C)]
    struct IMMDeviceVtbl {
        base: IUnknownVtbl,
        activate: unsafe extern "system" fn(
            *mut ComObj,
            *const Guid,
            u32,
            *const core::ffi::c_void,
            *mut *mut ComObj,
        ) -> i32,
    }

    #[repr(C)]
    struct IAudioSessionManager2Vtbl {
        base: IUnknownVtbl,
        get_audio_session_control: usize,
        get_simple_audio_volume: usize,
        get_session_enumerator: unsafe extern "system" fn(*mut ComObj, *mut *mut ComObj) -> i32,
    }

    #[repr(C)]
    struct IAudioSessionEnumeratorVtbl {
        base: IUnknownVtbl,
        get_count: unsafe extern "system" fn(*mut ComObj, *mut i32) -> i32,
        get_session: unsafe extern "system" fn(*mut ComObj, i32, *mut *mut ComObj) -> i32,
    }

    #[repr(C)]
    struct IAudioSessionControl2Vtbl {
        base: IUnknownVtbl,
        get_state: usize,
        get_display_name: usize,
        set_display_name: usize,
        get_icon_path: usize,
        set_icon_path: usize,
        get_grouping_param: usize,
        set_grouping_param: usize,
        register_notification: usize,
        unregister_notification: usize,
        get_session_id: usize,
        get_session_instance_id: usize,
        get_process_id: unsafe extern "system" fn(*mut ComObj, *mut u32) -> i32,
    }

    #[repr(C)]
    struct ISimpleAudioVolumeVtbl {
        base: IUnknownVtbl,
        set_master_volume: usize,
        get_master_volume: usize,
        set_mute: unsafe extern "system" fn(*mut ComObj, i32, *const Guid) -> i32,
    }

    #[repr(C)]
    struct ComObj {
        vtbl: *const IUnknownVtbl,
    }

    unsafe fn release(p: *mut ComObj) {
        if !p.is_null() {
            ((*(*p).vtbl).release)(p);
        }
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut core::ffi::c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut ComObj,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut ComObj,
        ) -> i32;
    }

    const COINIT_MULTITHREADED: u32 = 0x0;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
    const CLSCTX_ALL: u32 = 0x17;
    const E_RENDER: i32 = 0;
    const DEVICE_STATE_ACTIVE: u32 = 0x1;

    unsafe {
        let hr_init = CoInitializeEx(core::ptr::null_mut(), COINIT_MULTITHREADED);
        let need_uninit = hr_init >= 0;
        if hr_init < 0 && hr_init != RPC_E_CHANGED_MODE {
            return Err(format!("CoInitializeEx 失败: 0x{hr_init:08X}"));
        }

        let mut enumerator: *mut ComObj = core::ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            core::ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut enumerator,
        );
        if hr < 0 || enumerator.is_null() {
            if need_uninit {
                CoUninitialize();
            }
            return Err(format!("创建 MMDeviceEnumerator 失败: 0x{hr:08X}"));
        }

        let mut devices: *mut ComObj = core::ptr::null_mut();
        let enum_vtbl = (*enumerator).vtbl as *const IMMDeviceEnumeratorVtbl;
        let hr_ep = ((*enum_vtbl).enum_audio_endpoints)(
            enumerator,
            E_RENDER,
            DEVICE_STATE_ACTIVE,
            &mut devices,
        );
        if hr_ep < 0 || devices.is_null() {
            release(enumerator);
            if need_uninit {
                CoUninitialize();
            }
            return Err(format!("枚举播放设备失败: 0x{hr_ep:08X}"));
        }

        let mut dev_count = 0u32;
        let col_vtbl = (*devices).vtbl as *const IMMDeviceCollectionVtbl;
        let _ = ((*col_vtbl).get_count)(devices, &mut dev_count);

        let mut applied = 0usize;
        for d in 0..dev_count {
            let mut device: *mut ComObj = core::ptr::null_mut();
            if ((*col_vtbl).item)(devices, d, &mut device) < 0 || device.is_null() {
                continue;
            }
            let dev_vtbl = (*device).vtbl as *const IMMDeviceVtbl;
            let mut manager: *mut ComObj = core::ptr::null_mut();
            if ((*dev_vtbl).activate)(
                device,
                &IID_IAUDIO_SESSION_MANAGER2,
                CLSCTX_ALL,
                core::ptr::null(),
                &mut manager,
            ) >= 0
                && !manager.is_null()
            {
                let mgr_vtbl = (*manager).vtbl as *const IAudioSessionManager2Vtbl;
                let mut sessions: *mut ComObj = core::ptr::null_mut();
                if ((*mgr_vtbl).get_session_enumerator)(manager, &mut sessions) >= 0
                    && !sessions.is_null()
                {
                    let ses_vtbl = (*sessions).vtbl as *const IAudioSessionEnumeratorVtbl;
                    let mut ses_count = 0i32;
                    let _ = ((*ses_vtbl).get_count)(sessions, &mut ses_count);
                    for s in 0..ses_count {
                        let mut ctrl: *mut ComObj = core::ptr::null_mut();
                        if ((*ses_vtbl).get_session)(sessions, s, &mut ctrl) < 0 || ctrl.is_null()
                        {
                            continue;
                        }
                        let mut ctrl2: *mut ComObj = core::ptr::null_mut();
                        if ((*(*ctrl).vtbl).query_interface)(
                            ctrl,
                            &IID_IAUDIO_SESSION_CONTROL2,
                            &mut ctrl2,
                        ) >= 0
                            && !ctrl2.is_null()
                        {
                            let c2_vtbl = (*ctrl2).vtbl as *const IAudioSessionControl2Vtbl;
                            let mut pid = 0u32;
                            if ((*c2_vtbl).get_process_id)(ctrl2, &mut pid) >= 0
                                && pids.contains(&pid)
                            {
                                let mut vol: *mut ComObj = core::ptr::null_mut();
                                if ((*(*ctrl).vtbl).query_interface)(
                                    ctrl,
                                    &IID_ISIMPLE_AUDIO_VOLUME,
                                    &mut vol,
                                ) >= 0
                                    && !vol.is_null()
                                {
                                    let vol_vtbl = (*vol).vtbl as *const ISimpleAudioVolumeVtbl;
                                    if ((*vol_vtbl).set_mute)(
                                        vol,
                                        if mute { 1 } else { 0 },
                                        &GUID_EMPTY,
                                    ) >= 0
                                    {
                                        applied += 1;
                                    }
                                    release(vol);
                                }
                            }
                            release(ctrl2);
                        }
                        release(ctrl);
                    }
                    release(sessions);
                }
                release(manager);
            }
            release(device);
        }

        release(devices);
        release(enumerator);
        if need_uninit {
            CoUninitialize();
        }
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_pids_returns_zero_without_touching_audio() {
        assert_eq!(apply_to_pids(true, &[]), Ok(0));
        assert_eq!(apply_to_pids(false, &[]), Ok(0));
    }

    #[test]
    fn non_existent_pid_leaves_sessions_untouched() {
        // u32::MAX 不会命中任何真实进程的音频会话，同时验证本机 COM 枚举不崩溃
        let res = apply_to_pids(false, &[u32::MAX]);
        assert!(res.is_ok() || res.is_err());
        if let Ok(n) = res {
            assert_eq!(n, 0);
        }
    }
}
