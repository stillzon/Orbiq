#define UNICODE
#define _UNICODE
#define WIN32_LEAN_AND_MEAN
#define INITGUID

#include <windows.h>
#include <shlwapi.h>
#include <thumbcache.h>
#include <propsys.h>
#include <wincodec.h>
#include <shlobj.h>
#include <atomic>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

// {E4B9D2A1-7F3C-4B8E-9A1D-2C5E8F0B4A10}
static const CLSID CLSID_OrbiqThumbnailProvider = {
    0xe4b9d2a1, 0x7f3c, 0x4b8e, { 0x9a, 0x1d, 0x2c, 0x5e, 0x8f, 0x0b, 0x4a, 0x10 }
};

static const wchar_t* kClsidStr = L"{E4B9D2A1-7F3C-4B8E-9A1D-2C5E8F0B4A10}";
static const wchar_t* kThumbShellEx = L"{e357fccd-a995-4576-b01f-234630154e96}";
static const wchar_t* kExts[] = {
    L".blend", L".glb", L".gltf", L".obj", L".stl", L".fbx", L".dae", L".3ds", L".ply"
};

static HINSTANCE g_hInst = nullptr;
static std::atomic<long> g_dllRef{0};

static std::wstring infer_ext_from_header(const uint8_t* d, size_t n) {
    if (n >= 7 && memcmp(d, "BLENDER", 7) == 0) return L".blend";
    if (n >= 4 && d[0] == 0x28 && d[1] == 0xB5 && d[2] == 0x2F && d[3] == 0xFD) return L".blend";
    if (n >= 4 && memcmp(d, "glTF", 4) == 0) return L".glb";
    if (n >= 11 && memcmp(d, "Kaydara FBX", 11) == 0) return L".fbx";
    if (n >= 4 && (memcmp(d, "ply\n", 4) == 0 || memcmp(d, "ply\r", 4) == 0)) return L".ply";
    if (n >= 6 && memcmp(d, "solid ", 6) == 0) return L".stl";
    if (n >= 5 && memcmp(d, "<?xml", 5) == 0) return L".dae";
    for (size_t i = 0; i < n && i < 64; ++i) {
        if (d[i] == '{') return L".gltf";
        if (d[i] > ' ') break;
    }
    if (n >= 84) {
        uint32_t tris = 0;
        memcpy(&tris, d + 80, 4);
        if (tris > 0 && tris < 10000000) return L".stl";
    }
    return L".obj";
}

class OrbiqThumbProvider : public IInitializeWithFile, public IInitializeWithStream, public IThumbnailProvider {
public:
    OrbiqThumbProvider() : m_ref(1) {
        g_dllRef.fetch_add(1, std::memory_order_relaxed);
    }

    ~OrbiqThumbProvider() {
        clear_temp_input();
        g_dllRef.fetch_sub(1, std::memory_order_relaxed);
    }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IThumbnailProvider)) {
            *ppv = static_cast<IThumbnailProvider*>(this);
        } else if (IsEqualIID(riid, IID_IInitializeWithFile)) {
            *ppv = static_cast<IInitializeWithFile*>(this);
        } else if (IsEqualIID(riid, IID_IInitializeWithStream)) {
            *ppv = static_cast<IInitializeWithStream*>(this);
        } else {
            return E_NOINTERFACE;
        }
        AddRef();
        return S_OK;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(m_ref.fetch_add(1, std::memory_order_relaxed) + 1);
    }

    ULONG STDMETHODCALLTYPE Release() override {
        long r = m_ref.fetch_sub(1, std::memory_order_acq_rel) - 1;
        if (r == 0) delete this;
        return static_cast<ULONG>(r);
    }

    HRESULT STDMETHODCALLTYPE Initialize(LPCWSTR pszFilePath, DWORD) override {
        if (!pszFilePath || !*pszFilePath) return E_INVALIDARG;
        clear_temp_input();
        m_filePath = pszFilePath;
        m_isTempInput = false;
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE Initialize(IStream* pstream, DWORD) override {
        if (!pstream) return E_INVALIDARG;
        clear_temp_input();

        STATSTG st{};
        std::wstring ext;
        if (SUCCEEDED(pstream->Stat(&st, STATFLAG_DEFAULT)) && st.pwcsName) {
            const wchar_t* dot = wcsrchr(st.pwcsName, L'.');
            if (dot) ext = dot;
            CoTaskMemFree(st.pwcsName);
        }

        LARGE_INTEGER zero{};
        pstream->Seek(zero, STREAM_SEEK_SET, nullptr);

        std::vector<uint8_t> buf;
        uint8_t chunk[65536];
        ULONG readBytes = 0;
        while (SUCCEEDED(pstream->Read(chunk, sizeof(chunk), &readBytes)) && readBytes > 0) {
            buf.insert(buf.end(), chunk, chunk + readBytes);
            if (buf.size() > 512ULL * 1024ULL * 1024ULL) break;
        }
        if (buf.empty()) return E_FAIL;

        if (ext.empty()) {
            ext = infer_ext_from_header(buf.data(), buf.size());
        }

        wchar_t tmpDir[MAX_PATH]{};
        GetTempPathW(MAX_PATH, tmpDir);
        wchar_t tmpName[MAX_PATH]{};
        swprintf(tmpName, MAX_PATH, L"%sorbiq_in_%lu_%lu%s",
                 tmpDir, GetCurrentProcessId(), GetCurrentThreadId(), ext.c_str());

        HANDLE hFile = CreateFileW(tmpName, GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_TEMPORARY, nullptr);
        if (hFile == INVALID_HANDLE_VALUE) return E_FAIL;
        DWORD written = 0;
        BOOL ok = WriteFile(hFile, buf.data(), static_cast<DWORD>(buf.size()), &written, nullptr);
        CloseHandle(hFile);
        if (!ok || written != buf.size()) {
            DeleteFileW(tmpName);
            return E_FAIL;
        }

        m_filePath = tmpName;
        m_isTempInput = true;
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE GetThumbnail(UINT cx, HBITMAP* phbmp, WTS_ALPHATYPE* pdwAlpha) override {
        if (!phbmp || !pdwAlpha) return E_POINTER;
        *phbmp = nullptr;
        *pdwAlpha = WTSAT_UNKNOWN;
        if (m_filePath.empty()) return E_UNEXPECTED;

        wchar_t dllPath[MAX_PATH]{};
        if (GetModuleFileNameW(g_hInst, dllPath, MAX_PATH) == 0) return E_FAIL;
        PathRemoveFileSpecW(dllPath);
        std::wstring orbiqExe = std::wstring(dllPath) + L"\\orbiq.exe";
        if (GetFileAttributesW(orbiqExe.c_str()) == INVALID_FILE_ATTRIBUTES) {
            wchar_t regPath[MAX_PATH]{};
            DWORD regBytes = sizeof(regPath);
            if (RegGetValueW(HKEY_CURRENT_USER, L"Software\\Orbiq", L"ExePath",
                             RRF_RT_REG_SZ, nullptr, regPath, &regBytes) == ERROR_SUCCESS &&
                regPath[0] != 0 &&
                GetFileAttributesW(regPath) != INVALID_FILE_ATTRIBUTES) {
                orbiqExe = regPath;
            } else {
                return HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND);
            }
        }

        wchar_t tmpDir[MAX_PATH]{};
        GetTempPathW(MAX_PATH, tmpDir);
        wchar_t outPng[MAX_PATH]{};
        swprintf(outPng, MAX_PATH, L"%sorbiq_out_%lu_%lu.png",
                 tmpDir, GetCurrentProcessId(), GetCurrentThreadId());

        UINT clamped = cx < 64 ? 64 : (cx > 1024 ? 1024 : cx);
        wchar_t cmd[2048]{};
        swprintf(cmd, 2048, L"\"%s\" --thumbnail \"%s\" \"%s\" %u",
                 orbiqExe.c_str(), m_filePath.c_str(), outPng, clamped);

        STARTUPINFOW si{};
        si.cb = sizeof(si);
        si.dwFlags = STARTF_USESHOWWINDOW;
        si.wShowWindow = SW_HIDE;
        PROCESS_INFORMATION pi{};
        if (!CreateProcessW(nullptr, cmd, nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi)) {
            return E_FAIL;
        }

        DWORD wait = WaitForSingleObject(pi.hProcess, 20000);
        DWORD exitCode = 1;
        GetExitCodeProcess(pi.hProcess, &exitCode);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);

        if (wait != WAIT_OBJECT_0 || exitCode != 0) {
            DeleteFileW(outPng);
            return E_FAIL;
        }

        HRESULT hr = load_png_to_hbitmap(outPng, phbmp);
        DeleteFileW(outPng);
        if (SUCCEEDED(hr)) {
            *pdwAlpha = WTSAT_ARGB;
        }
        return hr;
    }

private:
    std::atomic<long> m_ref;
    std::wstring m_filePath;
    bool m_isTempInput = false;

    void clear_temp_input() {
        if (m_isTempInput && !m_filePath.empty()) {
            DeleteFileW(m_filePath.c_str());
        }
        m_filePath.clear();
        m_isTempInput = false;
    }

    static HRESULT load_png_to_hbitmap(const wchar_t* pngPath, HBITMAP* phbmp) {
        IWICImagingFactory* factory = nullptr;
        HRESULT hr = CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER,
                                      IID_PPV_ARGS(&factory));
        if (FAILED(hr)) return hr;

        IWICBitmapDecoder* decoder = nullptr;
        hr = factory->CreateDecoderFromFilename(pngPath, nullptr, GENERIC_READ,
                                                WICDecodeMetadataCacheOnLoad, &decoder);
        if (FAILED(hr)) {
            factory->Release();
            return hr;
        }

        IWICBitmapFrameDecode* frame = nullptr;
        hr = decoder->GetFrame(0, &frame);
        if (FAILED(hr)) {
            decoder->Release();
            factory->Release();
            return hr;
        }

        IWICFormatConverter* conv = nullptr;
        hr = factory->CreateFormatConverter(&conv);
        if (SUCCEEDED(hr)) {
            hr = conv->Initialize(frame, GUID_WICPixelFormat32bppPBGRA,
                                  WICBitmapDitherTypeNone, nullptr, 0.0, WICBitmapPaletteTypeCustom);
        }

        UINT w = 0, h = 0;
        if (SUCCEEDED(hr)) {
            hr = conv->GetSize(&w, &h);
        }

        HBITMAP hbmp = nullptr;
        if (SUCCEEDED(hr) && w > 0 && h > 0) {
            BITMAPINFO bi{};
            bi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
            bi.bmiHeader.biWidth = static_cast<LONG>(w);
            bi.bmiHeader.biHeight = -static_cast<LONG>(h); // top-down DIB
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;

            void* bits = nullptr;
            HDC hdc = GetDC(nullptr);
            hbmp = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &bits, nullptr, 0);
            ReleaseDC(nullptr, hdc);

            if (hbmp && bits) {
                UINT stride = w * 4;
                hr = conv->CopyPixels(nullptr, stride, stride * h, static_cast<BYTE*>(bits));
                if (FAILED(hr)) {
                    DeleteObject(hbmp);
                    hbmp = nullptr;
                }
            } else {
                hr = E_OUTOFMEMORY;
            }
        }

        if (conv) conv->Release();
        frame->Release();
        decoder->Release();
        factory->Release();

        if (SUCCEEDED(hr) && hbmp) {
            *phbmp = hbmp;
            return S_OK;
        }
        return FAILED(hr) ? hr : E_FAIL;
    }
};

class OrbiqClassFactory : public IClassFactory {
public:
    OrbiqClassFactory() : m_ref(1) {
        g_dllRef.fetch_add(1, std::memory_order_relaxed);
    }
    ~OrbiqClassFactory() {
        g_dllRef.fetch_sub(1, std::memory_order_relaxed);
    }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        *ppv = nullptr;
        if (IsEqualIID(riid, IID_IUnknown) || IsEqualIID(riid, IID_IClassFactory)) {
            *ppv = static_cast<IClassFactory*>(this);
            AddRef();
            return S_OK;
        }
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return static_cast<ULONG>(m_ref.fetch_add(1, std::memory_order_relaxed) + 1);
    }

    ULONG STDMETHODCALLTYPE Release() override {
        long r = m_ref.fetch_sub(1, std::memory_order_acq_rel) - 1;
        if (r == 0) delete this;
        return static_cast<ULONG>(r);
    }

    HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown* pOuter, REFIID riid, void** ppv) override {
        if (pOuter) return CLASS_E_NOAGGREGATION;
        auto* inst = new (std::nothrow) OrbiqThumbProvider();
        if (!inst) return E_OUTOFMEMORY;
        HRESULT hr = inst->QueryInterface(riid, ppv);
        inst->Release();
        return hr;
    }

    HRESULT STDMETHODCALLTYPE LockServer(BOOL fLock) override {
        if (fLock) g_dllRef.fetch_add(1, std::memory_order_relaxed);
        else g_dllRef.fetch_sub(1, std::memory_order_relaxed);
        return S_OK;
    }

private:
    std::atomic<long> m_ref;
};

static HRESULT set_hkcu_sz(const wchar_t* subkey, const wchar_t* name, const wchar_t* val) {
    HKEY hk = nullptr;
    LONG rc = RegCreateKeyExW(HKEY_CURRENT_USER, subkey, 0, nullptr, 0, KEY_WRITE, nullptr, &hk, nullptr);
    if (rc != ERROR_SUCCESS) return HRESULT_FROM_WIN32(rc);
    DWORD bytes = static_cast<DWORD>((wcslen(val) + 1) * sizeof(wchar_t));
    rc = RegSetValueExW(hk, name, 0, REG_SZ, reinterpret_cast<const BYTE*>(val), bytes);
    RegCloseKey(hk);
    return HRESULT_FROM_WIN32(rc);
}

extern "C" BOOL WINAPI DllMain(HINSTANCE hinst, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        g_hInst = hinst;
        DisableThreadLibraryCalls(hinst);
    }
    return TRUE;
}

extern "C" HRESULT __stdcall DllCanUnloadNow(void) {
    return g_dllRef.load(std::memory_order_acquire) == 0 ? S_OK : S_FALSE;
}

extern "C" HRESULT __stdcall DllGetClassObject(REFCLSID rclsid, REFIID riid, LPVOID* ppv) {
    if (!IsEqualCLSID(rclsid, CLSID_OrbiqThumbnailProvider)) return CLASS_E_CLASSNOTAVAILABLE;
    auto* f = new (std::nothrow) OrbiqClassFactory();
    if (!f) return E_OUTOFMEMORY;
    HRESULT hr = f->QueryInterface(riid, ppv);
    f->Release();
    return hr;
}

extern "C" HRESULT __stdcall DllRegisterServer(void) {
    wchar_t dllPath[MAX_PATH]{};
    if (GetModuleFileNameW(g_hInst, dllPath, MAX_PATH) == 0) return E_FAIL;

    std::wstring base = std::wstring(L"Software\\Classes\\CLSID\\") + kClsidStr;
    HRESULT hr = set_hkcu_sz(base.c_str(), nullptr, L"Orbiq 3D Thumbnail Provider");
    if (FAILED(hr)) return hr;
    std::wstring inproc = base + L"\\InprocServer32";
    hr = set_hkcu_sz(inproc.c_str(), nullptr, dllPath);
    if (FAILED(hr)) return hr;
    hr = set_hkcu_sz(inproc.c_str(), L"ThreadingModel", L"Apartment");
    if (FAILED(hr)) return hr;

    for (const wchar_t* ext : kExts) {
        std::wstring sk = std::wstring(L"Software\\Classes\\") + ext + L"\\ShellEx\\" + kThumbShellEx;
        hr = set_hkcu_sz(sk.c_str(), nullptr, kClsidStr);
        if (FAILED(hr)) return hr;
    }
    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, nullptr, nullptr);
    return S_OK;
}

extern "C" HRESULT __stdcall DllUnregisterServer(void) {
    for (const wchar_t* ext : kExts) {
        std::wstring sk = std::wstring(L"Software\\Classes\\") + ext + L"\\ShellEx\\" + kThumbShellEx;
        RegDeleteTreeW(HKEY_CURRENT_USER, sk.c_str());
    }
    std::wstring base = std::wstring(L"Software\\Classes\\CLSID\\") + kClsidStr;
    RegDeleteTreeW(HKEY_CURRENT_USER, base.c_str());
    SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, nullptr, nullptr);
    return S_OK;
}
