/* xinput1_3.c —— EfootballBot 虚拟手柄「进程内代理」DLL（v2.0）
 *
 * 目的：让 bot 的手柄状态只出现在目标游戏进程里，系统 XInput 与前台其他应用完全不受影响。
 * 原理：游戏目录下的 xinput1_3.dll / xinput1_4.dll 先于 System32 被加载（非 KnownDLL，
 *       eFootball.exe 静态按序号导入 #2/#3）；本 DLL 转发所有调用到 System32 真身
 *       （按自身版本优先加载并自动回退 1_4 / 1_3 / 9_1_0），仅当「Enable=1 + 共享内存 ACTIVE
 *       + 心跳新鲜 + 进程名在名单 + 目标位匹配」时，把 slot0 替换成 Worker 写入的状态。
 *
 * v2.0 关键修复：
 * 1. 反 Steam hook 改为「仅在 Bot 激活期间按 8 字节原子覆写，Bot 停止/心跳过期瞬间原子还原
 *    Steam 原 hook 字节」——彻底解决关闭 bot 后 Steam Input（DualSense/DS4/Switch/Xbox）
 *    永久失效、必须删除代理 DLL 才能恢复的问题。
 * 2. 区分 xinput1_3 / xinput1_4 代理变体，优先加载同版本 System32 真身并自动回退到
 *    xinput1_4.dll / xinput1_3.dll / xinput9_1_0.dll，杜绝缺少 DX2010 运行库的 Win10/11
 *    机器上 g_real.GetState == NULL 导致所有手柄永远返回 1167 的问题。
 * 3. 补齐 XInputGetStateEx(#100) 与 XInputGetAudioDeviceIds(#10) 的原生透传，并生效 Enable=0。
 */
#ifndef _CRT_SECURE_NO_WARNINGS
#define _CRT_SECURE_NO_WARNINGS
#endif
#include <windows.h>
#include <stdint.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
#include "pad_shared.h"

#ifndef _countof
#define _countof(a) (sizeof(a) / sizeof((a)[0]))
#endif

#define PROXY_VERSION_STR L"2.0"

/* ---------------- XInput 类型/常量（不链接 xinput.lib，避免自引用） ---------------- */
#define XINPUT_GAMEPAD_DPAD_UP        0x0001
#define XINPUT_GAMEPAD_GUIDE          0x0400
/* 与 winerror.h 的 ERROR_* 同名会撞，前缀化；数值取自 xinput.h */
#define XI_ERROR_DEVICE_NOT_CONNECTED 1167L
#define XI_ERROR_EMPTY                1168L
#define XINPUT_FLAG_GAMEPAD           0x00000001
#define XINPUT_DEVTYPE_GAMEPAD        0x01
#define XINPUT_DEVSUBTYPE_GAMEPAD     0x01
#define BATTERY_TYPE_WIRED            0x01
#define BATTERY_LEVEL_FULL            0x03

typedef struct { WORD wButtons; BYTE bLeftTrigger, bRightTrigger;
                 SHORT sThumbLX, sThumbLY, sThumbRX, sThumbRY; } XINPUT_GAMEPAD;
typedef struct { DWORD dwPacketNumber; XINPUT_GAMEPAD Gamepad; } XINPUT_STATE;
typedef struct { WORD wLeftMotorSpeed, wRightMotorSpeed; } XINPUT_VIBRATION;
typedef struct { BYTE Type, SubType; WORD Flags; XINPUT_GAMEPAD Gamepad; XINPUT_VIBRATION Vibration; } XINPUT_CAPABILITIES;
typedef struct { BYTE BatteryType, BatteryLevel; } XINPUT_BATTERY_INFORMATION;
typedef struct { WORD VirtualKey; WCHAR Unicode; WORD Flags; BYTE UserIndex; BYTE HidCode; } XINPUT_KEYSTROKE;

typedef DWORD (WINAPI *PFN_GET_STATE)(DWORD, XINPUT_STATE*);
typedef DWORD (WINAPI *PFN_SET_STATE)(DWORD, XINPUT_VIBRATION*);
typedef DWORD (WINAPI *PFN_GET_CAPS)(DWORD, DWORD, XINPUT_CAPABILITIES*);
typedef void  (WINAPI *PFN_ENABLE)(BOOL);
typedef DWORD (WINAPI *PFN_GET_BATTERY)(DWORD, BYTE, XINPUT_BATTERY_INFORMATION*);
typedef DWORD (WINAPI *PFN_GET_KEYSTROKE)(DWORD, DWORD, XINPUT_KEYSTROKE*);
typedef DWORD (WINAPI *PFN_GET_GUIDS)(DWORD, GUID*, GUID*);
typedef DWORD (WINAPI *PFN_GET_AUDIO_IDS)(DWORD, WCHAR*, UINT*, WCHAR*, UINT*);

/* ---------------- 全局状态 ---------------- */
static struct {
    PFN_GET_STATE      GetState;
    PFN_GET_STATE      GetStateEx;
    PFN_SET_STATE      SetState;
    PFN_GET_CAPS       GetCaps;
    PFN_ENABLE         Enable;
    PFN_GET_BATTERY    GetBattery;
    PFN_GET_KEYSTROKE  GetKeystroke;
    PFN_GET_GUIDS      GetGuids;
    PFN_GET_AUDIO_IDS  GetAudioDeviceIds;
} g_real;

static WCHAR        g_dllDir[MAX_PATH];
static WCHAR        g_iniPath[MAX_PATH];
static WCHAR        g_logPath[MAX_PATH];
static WCHAR        g_targets[8][64];
static int          g_targetCount;
static UINT         g_targetBit = PAD_TARGET_GLOBAL;
static PadSharedV1* g_shm;
static HANDLE       g_shmHandle;
static BOOL         g_whitelisted;
static BOOL         g_enabled = TRUE;
static BOOL         g_counterHook = TRUE;
static ULONGLONG    g_heartbeatTimeout = PAD_HEARTBEAT_TIMEOUT_MS;
static volatile LONG g_initState;          /* 0=未初始化 1=初始化中 2=完成 */
static volatile LONG g_packet;
static volatile LONG g_userEnabled = 1;
static volatile LONG g_syntheticCalls;
static HMODULE      g_selfModule;
static BOOL         g_callerScope = TRUE;
static ULONGLONG    g_lastScopeLog;
typedef USHORT (WINAPI *PFN_RTL_CAPTURE)(ULONG FramesToSkip, ULONG FramesToCapture, PVOID* BackTrace, PULONG BackTraceHash);
static PFN_RTL_CAPTURE g_capture;

/* 可逆反 hook 状态（由 g_hookLock 保护） */
static CRITICAL_SECTION g_hookLock;
static BOOL             g_hookLockReady;
static volatile LONG    g_hookHijacked;
static LONG64           g_savedHookBytes;
static LONG64           g_ourHookBytes;
static void*            g_steamTarget;
static HANDLE           g_stopEvent;
static HANDLE           g_watchdogThread;

/* ---------------- 日志 ---------------- */
static void LogW(const WCHAR* fmt, ...)
{
    if (!g_logPath[0]) return;
    WCHAR buf[1024];
    va_list ap; va_start(ap, fmt);
    vswprintf(buf, _countof(buf), fmt, ap);
    va_end(ap);
    buf[_countof(buf) - 1] = 0;

    /* UTF-8 落盘：不依赖 locale，MSVC / mingw 行为一致 */
    char utf8[4096];
    int n = WideCharToMultiByte(CP_UTF8, 0, buf, -1, utf8, (int)sizeof(utf8) - 1, NULL, NULL);
    if (n <= 0) return;
    utf8[n - 1] = 0;

    FILE* f = _wfopen(g_logPath, L"ab");
    if (!f) return;
    SYSTEMTIME st; GetLocalTime(&st);
    char head[64];
    int h = sprintf(head, "[%04d-%02d-%02d %02d:%02d:%02d] ",
                    st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond);
    if (h > 0) fwrite(head, 1, (size_t)h, f);
    fwrite(utf8, 1, strlen(utf8), f);
    fwrite("\r\n", 1, 2, f);
    fclose(f);
}

/* 序号 1 占位：System32 里导出名是 DllMain（真实入口），这里放个空桩保证
 * 「按序号导入」的游戏不会因为查不到 #1 而加载失败（没有任何游戏导它）。 */
void __stdcall ProxyOrdinal1(void) { }

/* 导出函数前置声明（SyncCounterHook 需要取地址） */
__declspec(noinline) DWORD WINAPI XInputGetState(DWORD idx, XINPUT_STATE* st);
static DWORD WINAPI FilterGetState(DWORD idx, XINPUT_STATE* st);
static BOOL BotIsActive(void);

/* ---------------- 可逆内联 JMP 改写（仅在 Bot 激活期间生效，停机即原子还原） ---------------- */
static BOOL AtomicPatch8(void* at, LONG64 val)
{
    /* x64 上 8 字节对齐写保证指令抓取原子性，绝不产生半截 E9 指令 */
    if (((uintptr_t)at & 7u) != 0) return FALSE;
    DWORD old = 0;
    if (!VirtualProtect(at, 8, PAGE_EXECUTE_READWRITE, &old)) return FALSE;
    InterlockedExchange64((volatile LONG64*)at, val);
    VirtualProtect(at, 8, old, &old);
    FlushInstructionCache(GetCurrentProcess(), at, 8);
    return TRUE;
}

static void SyncCounterHook(BOOL wantHijack)
{
    if (!g_counterHook || !g_hookLockReady) return;

    EnterCriticalSection(&g_hookLock);
    unsigned char* p = (unsigned char*)&XInputGetState;
    LONG64 cur = 0;
    memcpy(&cur, p, sizeof(cur));
    unsigned char curBytes[8];
    memcpy(curBytes, &cur, sizeof(curBytes));

    if (wantHijack) {
        if (curBytes[0] == 0xE9) {
            int32_t rel = 0;
            memcpy(&rel, curBytes + 1, sizeof(rel));
            void* target = (void*)(p + 5 + rel);
            if (target != (void*)&FilterGetState) {
                intptr_t diff = (unsigned char*)&FilterGetState - (p + 5);
                if (diff >= INT32_MIN && diff <= INT32_MAX) {
                    int32_t ourRel = (int32_t)diff;
                    unsigned char newBytes[8];
                    memcpy(newBytes, curBytes, sizeof(newBytes));
                    newBytes[0] = 0xE9;
                    memcpy(newBytes + 1, &ourRel, sizeof(ourRel));
                    LONG64 newVal = 0;
                    memcpy(&newVal, newBytes, sizeof(newVal));
                    if (AtomicPatch8(p, newVal)) {
                        g_savedHookBytes = cur;
                        g_ourHookBytes   = newVal;
                        g_steamTarget    = target;
                        InterlockedExchange(&g_hookHijacked, 1);
                        LogW(L"反 hook（Bot 激活）：XInputGetState 被 %p 改写，已临时指回本代理", target);
                    }
                }
            }
        }
    } else {
        if (InterlockedCompareExchange(&g_hookHijacked, 1, 1) != 0) {
            /* 仅当入口仍是本代理写入的 8 字节时才还原，避免覆盖第三方新写入的补丁 */
            if (cur == g_ourHookBytes) {
                if (AtomicPatch8(p, g_savedHookBytes)) {
                    InterlockedExchange(&g_hookHijacked, 0);
                    LogW(L"反 hook 释放（Bot 停止）：已原子还原 XInputGetState 原 hook -> %p", g_steamTarget);
                }
            } else {
                InterlockedExchange(&g_hookHijacked, 0);
            }
        }
    }
    LeaveCriticalSection(&g_hookLock);
}

static DWORD WINAPI HookWatchdog(LPVOID param)
{
    (void)param;
    for (;;) {
        if (g_stopEvent) {
            if (WaitForSingleObject(g_stopEvent, 200) != WAIT_TIMEOUT) {
                break;
            }
        } else {
            Sleep(200);
        }
        SyncCounterHook(BotIsActive());
    }
    SyncCounterHook(FALSE);
    return 0;
}

/* ---------------- 初始化 ---------------- */
static void BuildPath(WCHAR* out, size_t cch, const WCHAR* name)
{
    size_t len = 0;
    if (cch == 0) return;
    while (g_dllDir[len] && len + 1 < cch) { out[len] = g_dllDir[len]; len++; }
    out[len] = 0;
    if (len + 1 < cch) { out[len++] = L'\\'; out[len] = 0; }
    wcsncat(out, name, cch - len - 1);
}

/* 部署脚本常把 ini 存成 UTF-8 with BOM：GetPrivateProfileStringW 会把 BOM 当成
 * 第一行的第一个字符，导致 [proxy] 段读不到（表现：白名单永远判非目标）。
 * 这里就地去掉 BOM（幂等，只改前 3 字节）。 */
static void NormalizeIni(void)
{
    HANDLE f = CreateFileW(g_iniPath, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ, NULL,
                           OPEN_EXISTING, 0, NULL);
    if (f == INVALID_HANDLE_VALUE) return;
    BYTE head[3] = {0};
    DWORD read = 0;
    if (ReadFile(f, head, 3, &read, NULL) && read == 3 &&
        head[0] == 0xEF && head[1] == 0xBB && head[2] == 0xBF) {
        LARGE_INTEGER size; GetFileSizeEx(f, &size);
        DWORD rest = (DWORD)(size.QuadPart - 3);
        BYTE* buf = (BYTE*)malloc(rest ? rest : 1);
        if (buf) {
            DWORD got = 0;
            SetFilePointer(f, 3, NULL, FILE_BEGIN);
            if (ReadFile(f, buf, rest, &got, NULL) && got == rest) {
                SetFilePointer(f, 0, NULL, FILE_BEGIN);
                DWORD wrote = 0;
                if (WriteFile(f, buf, got, &wrote, NULL) && wrote == got) {
                    SetFilePointer(f, got, NULL, FILE_BEGIN);
                    SetEndOfFile(f);
                }
            }
            free(buf);
        }
    }
    CloseHandle(f);
}

static void LoadIni(void)
{
    WCHAR tmp[512];
    GetPrivateProfileStringW(L"proxy", L"TargetProcess", L"eFootball.exe", tmp, _countof(tmp), g_iniPath);
    g_targetCount = 0;
    WCHAR* cursor = tmp;
    while (*cursor && g_targetCount < 8) {
        WCHAR* start = cursor;
        while (*cursor && *cursor != L';' && *cursor != L',') cursor++;
        WCHAR* end = cursor;
        if (*cursor) *cursor++ = 0;
        while (start < end && *start == L' ') start++;
        while (end > start && end[-1] == L' ') end--;
        if (end > start) {
            size_t n = (size_t)(end - start);
            if (n > 63) n = 63;
            memcpy(g_targets[g_targetCount], start, n * sizeof(WCHAR));
            g_targets[g_targetCount][n] = 0;
            g_targetCount++;
        }
    }
    UINT id = GetPrivateProfileIntW(L"proxy", L"TargetId", 1, g_iniPath);
    g_targetBit = (id == 2) ? PAD_TARGET_CN : PAD_TARGET_GLOBAL;
    g_enabled = GetPrivateProfileIntW(L"proxy", L"Enable", 1, g_iniPath) != 0;
    g_counterHook = GetPrivateProfileIntW(L"proxy", L"CounterHook", 1, g_iniPath) != 0;
    g_callerScope = GetPrivateProfileIntW(L"proxy", L"CallerScope", 1, g_iniPath) != 0;
    g_heartbeatTimeout = (ULONGLONG)GetPrivateProfileIntW(L"proxy", L"HeartbeatTimeoutMs",
                                                         PAD_HEARTBEAT_TIMEOUT_MS, g_iniPath);
}

static BOOL ProcessIsTarget(void)
{
    WCHAR exe[MAX_PATH] = {0};
    GetModuleFileNameW(NULL, exe, MAX_PATH);
    const WCHAR* base = wcsrchr(exe, L'\\');
    base = base ? base + 1 : exe;
    for (int i = 0; i < g_targetCount; i++)
        if (_wcsicmp(base, g_targets[i]) == 0) return TRUE;
    return FALSE;
}

static HMODULE LoadSystemRealXInput(WCHAR* loadedName, size_t cchName)
{
    /* 按自身变体优先加载对应 System32 真身，缺失时自动回退，
     * 避免缺少 DX2010 运行库（无 System32\xinput1_3.dll）的 Win10/11 透传完全失效。 */
#ifdef PROXY_IS_1_4
    static const WCHAR* const kCandidates[] = {
        L"xinput1_4.dll", L"xinput1_3.dll", L"xinput9_1_0.dll"
    };
#else
    static const WCHAR* const kCandidates[] = {
        L"xinput1_3.dll", L"xinput1_4.dll", L"xinput9_1_0.dll"
    };
#endif

    WCHAR sysDir[MAX_PATH] = {0};
    GetSystemDirectoryW(sysDir, MAX_PATH);

    for (size_t i = 0; i < _countof(kCandidates); i++) {
        WCHAR full[MAX_PATH] = {0};
        _snwprintf(full, _countof(full) - 1, L"%ls\\%ls", sysDir, kCandidates[i]);
        HMODULE mod = LoadLibraryExW(full, NULL, LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
        if (!mod) mod = LoadLibraryExW(full, NULL, 0);
        if (mod && mod != g_selfModule) {
            if (loadedName && cchName > 0) {
                wcsncpy(loadedName, kCandidates[i], cchName - 1);
                loadedName[cchName - 1] = 0;
            }
            return mod;
        }
    }
    if (loadedName && cchName > 0) {
        wcsncpy(loadedName, L"<none>", cchName - 1);
        loadedName[cchName - 1] = 0;
    }
    return NULL;
}

static void OpenShared(void)
{
    WCHAR name[256];
    GetPrivateProfileStringW(L"proxy", L"SharedName", PAD_SHM_NAME, name, _countof(name), g_iniPath);
    g_shmHandle = OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, FALSE, name);
    if (!g_shmHandle) {
        /* Worker 没起 / 名字不一致：自己建一个空映射，避免崩溃，但必须留下可诊断的日志。 */
        g_shmHandle = CreateFileMappingW(INVALID_HANDLE_VALUE, NULL, PAGE_READWRITE, 0,
                                         sizeof(PadSharedV1), name);
        LogW(L"共享内存不存在，已自建空映射：名字=%ls（Worker 未启动或 ini 里的名字不一致）", name);
    }
    if (g_shmHandle)
        g_shm = (PadSharedV1*)MapViewOfFile(g_shmHandle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, sizeof(PadSharedV1));
}

static void InitOnce(void)
{
    if (InterlockedCompareExchange(&g_initState, 1, 0) != 0) {
        while (g_initState != 2) Sleep(1);
        return;
    }

    HMODULE self = NULL;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                       (LPCWSTR)&InitOnce, &self);
    g_selfModule = self;
    g_capture = (PFN_RTL_CAPTURE)GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "RtlCaptureStackBackTrace");
    GetModuleFileNameW(self, g_dllDir, MAX_PATH);
    WCHAR* slash = wcsrchr(g_dllDir, L'\\');
    if (slash) *slash = 0;
    BuildPath(g_iniPath, MAX_PATH, L"xinput_proxy.ini");
    BuildPath(g_logPath, MAX_PATH, L"xinput_proxy.log");

    NormalizeIni();
    LoadIni();
    g_whitelisted = ProcessIsTarget();

    WCHAR realName[64] = {0};
    HMODULE real = LoadSystemRealXInput(realName, _countof(realName));
    if (real) {
        g_real.GetState          = (PFN_GET_STATE)GetProcAddress(real, "XInputGetState");
        g_real.GetStateEx        = (PFN_GET_STATE)GetProcAddress(real, (LPCSTR)(ULONG_PTR)100);
        if (!g_real.GetStateEx)  g_real.GetStateEx = g_real.GetState;
        g_real.SetState          = (PFN_SET_STATE)GetProcAddress(real, "XInputSetState");
        g_real.GetCaps           = (PFN_GET_CAPS)GetProcAddress(real, "XInputGetCapabilities");
        g_real.Enable            = (PFN_ENABLE)GetProcAddress(real, "XInputEnable");
        g_real.GetBattery        = (PFN_GET_BATTERY)GetProcAddress(real, "XInputGetBatteryInformation");
        g_real.GetKeystroke      = (PFN_GET_KEYSTROKE)GetProcAddress(real, "XInputGetKeystroke");
        g_real.GetGuids          = (PFN_GET_GUIDS)GetProcAddress(real, "XInputGetDSoundAudioDeviceGuids");
        g_real.GetAudioDeviceIds = (PFN_GET_AUDIO_IDS)GetProcAddress(real, "XInputGetAudioDeviceIds");
    }
    OpenShared();

    if (GetPrivateProfileIntW(L"proxy", L"Log", 1, g_iniPath)) {
        LogW(L"代理 v%ls 已加载（变体=%ls）：进程=%ls 白名单=%d Enable=%d 目标位=0x%X 共享内存=%p 系统真身=%ls(%p)",
             PROXY_VERSION_STR,
#ifdef PROXY_IS_1_4
             L"1_4",
#else
             L"1_3",
#endif
             g_whitelisted ? L"命中" : L"非目标", g_whitelisted, g_enabled, g_targetBit, g_shm, realName, real);
    }

    if (g_whitelisted && g_enabled && g_counterHook) {
        /* 钉住模块引用计数：防止宿主（如 SDL2 或自测程序）调用 FreeLibrary 时在
         * HookWatchdog 退出前卸载 DLL 映像，彻底消除卸载竞态崩溃。 */
        HMODULE pinned = NULL;
        if (GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                (LPCWSTR)&InitOnce, &pinned)) {
            g_stopEvent = CreateEventW(NULL, TRUE, FALSE, NULL);
            g_watchdogThread = CreateThread(NULL, 0, HookWatchdog, NULL, 0, NULL);
        }
    }

    InterlockedExchange(&g_initState, 2);
}

/* ---------------- 调用方模块门禁 ---------------- */

/* 返回调用方是否属于"游戏自己的目录"（游戏 exe / EF*.dll / SDL2.dll 都在同一个 Binaries\Win64）。 */
static BOOL CallerIsGameModule(void)
{
    if (!g_callerScope) return TRUE;
    if (!g_capture) return TRUE;   /* 取不到回溯 API 时退回旧行为，避免误杀输入 */

    void* frames[16];
    USHORT n = g_capture(1, 16, frames, NULL);
    for (USHORT i = 0; i < n; i++) {
        HMODULE m = NULL;
        if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                                (LPCWSTR)frames[i], &m) || !m) continue;
        if (m == g_selfModule) continue;   /* 跳过本代理自己的导出/过滤函数 */

        WCHAR path[MAX_PATH];
        if (!GetModuleFileNameW(m, path, MAX_PATH)) return FALSE;
        size_t d = wcslen(g_dllDir);
        BOOL inside = _wcsnicmp(path, g_dllDir, d) == 0 && (path[d] == L'\\' || path[d] == 0);

        ULONGLONG now = GetTickCount64();
        if (!inside && now - g_lastScopeLog > 5000) {
            g_lastScopeLog = now;
            LogW(L"非游戏模块的 XInput 调用已透传（不喂合成状态）：%ls", path);
        }
        return inside;
    }
    return FALSE;   /* 调用方不在任何模块（JIT 等）：不喂，安全优先 */
}

/* ---------------- 共享内存读取（seqlock） ---------------- */
static BOOL ReadSnapshot(PadSharedV1* out)
{
    if (!g_shm) return FALSE;
    for (int i = 0; i < 4; i++) {
        LONG64 s1 = g_shm->seq;
        if (s1 & 1) continue;
        MemoryBarrier();
        memcpy(out, g_shm, sizeof(*out));
        MemoryBarrier();
        if (g_shm->seq == s1) return TRUE;
    }
    return FALSE;
}

static BOOL BotIsActive(void)
{
    PadSharedV1 snap;
    if (!g_whitelisted || !g_enabled) return FALSE;
    if (InterlockedCompareExchange(&g_userEnabled, 1, 1) == 0) return FALSE;
    if (!ReadSnapshot(&snap)) return FALSE;
    if (snap.magic != PAD_SHM_MAGIC || snap.version != PAD_SHM_VERSION) return FALSE;
    if (!(snap.flags & PAD_FLAG_ACTIVE)) return FALSE;
    if (!(snap.targetMask & g_targetBit)) return FALSE;
    if (GetTickCount64() - (ULONGLONG)snap.heartbeatMs > g_heartbeatTimeout) return FALSE;
    return TRUE;
}

static BOOL BotOwns(DWORD idx, PadSharedV1* snap)
{
    if (!g_whitelisted || !g_enabled || idx != 0) return FALSE;
    if (!CallerIsGameModule()) return FALSE;   /* Steam overlay 等非游戏模块一律透传 */
    if (InterlockedCompareExchange(&g_userEnabled, 1, 1) == 0) return FALSE; /* XInputEnable(FALSE) 期间透传 */
    if (!ReadSnapshot(snap)) return FALSE;
    if (snap->magic != PAD_SHM_MAGIC || snap->version != PAD_SHM_VERSION) return FALSE;
    if (!(snap->flags & PAD_FLAG_ACTIVE)) return FALSE;
    if (!(snap->targetMask & g_targetBit)) return FALSE;
    if (GetTickCount64() - (ULONGLONG)snap->heartbeatMs > g_heartbeatTimeout) return FALSE; /* Worker 已死 → 透传 */
    return TRUE;
}

static void NoteProxyUse(void)
{
    InterlockedIncrement(&g_syntheticCalls);
    if (g_shm) {
        g_shm->proxySeenMs = (LONG64)GetTickCount64();
        g_shm->proxyPid = GetCurrentProcessId();
        InterlockedIncrement(&g_shm->proxyCalls);
        g_shm->proxyFlags |= 1u;
    }
}

/* ---------------- 状态合成 ---------------- */
static void MaybeRestoreHookOnInactive(void)
{
    if (InterlockedCompareExchange(&g_hookHijacked, 1, 1) != 0 && !BotIsActive()) {
        SyncCounterHook(FALSE);
    }
}

static DWORD WINAPI FilterGetStateImpl(DWORD idx, XINPUT_STATE* st, BOOL extended)
{
    PadSharedV1 snap;
    if (st && BotOwns(idx, &snap)) {
        memset(st, 0, sizeof(*st));
        st->dwPacketNumber = (DWORD)InterlockedIncrement(&g_packet);
        if (snap.flags & PAD_FLAG_PANIC) { NoteProxyUse(); return ERROR_SUCCESS; }
        st->Gamepad.wButtons       = snap.buttons;
        st->Gamepad.bLeftTrigger   = snap.leftTrigger;
        st->Gamepad.bRightTrigger  = snap.rightTrigger;
        st->Gamepad.sThumbLX       = snap.thumbLX;
        st->Gamepad.sThumbLY       = snap.thumbLY;
        st->Gamepad.sThumbRX       = snap.thumbRX;
        st->Gamepad.sThumbRY       = snap.thumbRY;
        NoteProxyUse();
        return ERROR_SUCCESS;
    }
    MaybeRestoreHookOnInactive();
    if (extended && g_real.GetStateEx) return g_real.GetStateEx(idx, st);
    if (!g_real.GetState) return XI_ERROR_DEVICE_NOT_CONNECTED;
    return g_real.GetState(idx, st);
}

static DWORD WINAPI FilterGetState(DWORD idx, XINPUT_STATE* st)
{
    return FilterGetStateImpl(idx, st, FALSE);
}

/* ---------------- 导出函数（名称 + 序号，见 xinput1_3.def / xinput1_4.def） ---------------- */
__declspec(noinline) DWORD WINAPI XInputGetState(DWORD idx, XINPUT_STATE* st)
{
    InitOnce();
    return FilterGetState(idx, st);
}

DWORD WINAPI XInputGetStateEx(DWORD idx, XINPUT_STATE* st)
{
    InitOnce();
    return FilterGetStateImpl(idx, st, TRUE);
}

DWORD WINAPI XInputSetState(DWORD idx, XINPUT_VIBRATION* vib)
{
    InitOnce();
    PadSharedV1 snap;
    if (BotOwns(idx, &snap)) { NoteProxyUse(); return ERROR_SUCCESS; } /* 震动不落到真实手柄 */
    MaybeRestoreHookOnInactive();
    return g_real.SetState ? g_real.SetState(idx, vib) : XI_ERROR_DEVICE_NOT_CONNECTED;
}

DWORD WINAPI XInputGetCapabilities(DWORD idx, DWORD flags, XINPUT_CAPABILITIES* caps)
{
    InitOnce();
    PadSharedV1 snap;
    if (caps && BotOwns(idx, &snap)) {
        memset(caps, 0, sizeof(*caps));
        caps->Type      = XINPUT_DEVTYPE_GAMEPAD;
        caps->SubType   = XINPUT_DEVSUBTYPE_GAMEPAD;
        caps->Flags     = 0;
        caps->Gamepad.wButtons       = 0xF3FF;
        caps->Gamepad.bLeftTrigger   = 0xFF;
        caps->Gamepad.bRightTrigger  = 0xFF;
        caps->Gamepad.sThumbLX       = (SHORT)0xFFC0;
        caps->Gamepad.sThumbLY       = (SHORT)0xFFC0;
        caps->Gamepad.sThumbRX       = (SHORT)0xFFC0;
        caps->Gamepad.sThumbRY       = (SHORT)0xFFC0;
        caps->Vibration.wLeftMotorSpeed  = 0xFF;
        caps->Vibration.wRightMotorSpeed = 0xFF;
        NoteProxyUse();
        return ERROR_SUCCESS;
    }
    MaybeRestoreHookOnInactive();
    return g_real.GetCaps ? g_real.GetCaps(idx, flags, caps) : XI_ERROR_DEVICE_NOT_CONNECTED;
}

void WINAPI XInputEnable(BOOL enable)
{
    InitOnce();
    InterlockedExchange(&g_userEnabled, enable ? 1 : 0);
    if (g_real.Enable) g_real.Enable(enable);
}

DWORD WINAPI XInputGetBatteryInformation(DWORD idx, BYTE devType, XINPUT_BATTERY_INFORMATION* b)
{
    InitOnce();
    PadSharedV1 snap;
    if (b && BotOwns(idx, &snap)) {
        b->BatteryType  = BATTERY_TYPE_WIRED;
        b->BatteryLevel = BATTERY_LEVEL_FULL;
        NoteProxyUse();
        return ERROR_SUCCESS;
    }
    return g_real.GetBattery ? g_real.GetBattery(idx, devType, b) : XI_ERROR_DEVICE_NOT_CONNECTED;
}

DWORD WINAPI XInputGetKeystroke(DWORD idx, DWORD reserved, XINPUT_KEYSTROKE* ks)
{
    InitOnce();
    PadSharedV1 snap;
    if (BotOwns(idx, &snap)) { NoteProxyUse(); return XI_ERROR_EMPTY; }
    return g_real.GetKeystroke ? g_real.GetKeystroke(idx, reserved, ks) : XI_ERROR_DEVICE_NOT_CONNECTED;
}

DWORD WINAPI XInputGetDSoundAudioDeviceGuids(DWORD idx, GUID* render, GUID* capture)
{
    InitOnce();
    PadSharedV1 snap;
    if (BotOwns(idx, &snap)) {
        if (render)  memset(render, 0, sizeof(GUID));
        if (capture) memset(capture, 0, sizeof(GUID));
        return ERROR_SUCCESS;
    }
    return g_real.GetGuids ? g_real.GetGuids(idx, render, capture) : XI_ERROR_DEVICE_NOT_CONNECTED;
}

/* xinput1_4 独有导出：音频设备 ID（1_3 没有；靠 .def 决定导不导出） */
DWORD WINAPI XInputGetAudioDeviceIds(DWORD idx, WCHAR* render, UINT* renderCount,
                                     WCHAR* capture, UINT* captureCount)
{
    InitOnce();
    PadSharedV1 snap;
    if (BotOwns(idx, &snap)) {
        if (render && renderCount) *renderCount = 0;
        if (capture && captureCount) *captureCount = 0;
        NoteProxyUse();
        return ERROR_SUCCESS;
    }
    return g_real.GetAudioDeviceIds
        ? g_real.GetAudioDeviceIds(idx, render, renderCount, capture, captureCount)
        : XI_ERROR_DEVICE_NOT_CONNECTED;
}

/* 以下为未文档化接口的占位：返回“未连接”，避免依赖真身缺失 */
DWORD WINAPI XInputWaitForGuideButton(DWORD idx, DWORD flags, void* p) { (void)idx; (void)flags; (void)p; return XI_ERROR_DEVICE_NOT_CONNECTED; }
DWORD WINAPI XInputCancelGuideButtonWait(DWORD idx) { (void)idx; return XI_ERROR_DEVICE_NOT_CONNECTED; }
DWORD WINAPI XInputPowerOffController(DWORD idx) { (void)idx; return XI_ERROR_DEVICE_NOT_CONNECTED; }

BOOL WINAPI DllMain(HINSTANCE inst, DWORD reason, LPVOID reserved)
{
    (void)reserved;
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(inst);
        InitializeCriticalSection(&g_hookLock);
        g_hookLockReady = TRUE;
    } else if (reason == DLL_PROCESS_DETACH) {
        /* 绝不在 DllMain 中 WaitForSingleObject(线程句柄)——会与 loader lock 死锁。
         * 仅发退出事件并还原 hook 字节；进程退出时由 OS 回收其余句柄。 */
        if (g_stopEvent) {
            SetEvent(g_stopEvent);
        }
        if (reserved == NULL) {
            SyncCounterHook(FALSE);
        }
    }
    return TRUE;
}
