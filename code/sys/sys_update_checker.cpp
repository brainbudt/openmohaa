/*
===========================================================================
Copyright (C) 2025 the OpenMoHAA team

This file is part of OpenMoHAA source code.

OpenMoHAA source code is free software; you can redistribute it
and/or modify it under the terms of the GNU General Public License as
published by the Free Software Foundation; either version 2 of the License,
or (at your option) any later version.

OpenMoHAA source code is distributed in the hope that it will be
useful, but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with OpenMoHAA source code; if not, write to the Free Software
Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA  02110-1301  USA
===========================================================================
*/

#include "sys_update_checker.h"
#include "sys_curl.h"
#include "../qcommon/q_version.h"

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <exception>
#include <string>
#include <utility>

UpdateChecker updateChecker;

cvar_t	*com_updatecheck_enabled;
cvar_t	*com_updatecheck_interval;
static cvar_t *sys_net_enabled = NULL;

void Sys_UpdateChecker_Init()
{
    updateChecker.Init();
}

void Sys_UpdateChecker_Process()
{
    updateChecker.Process();
}

void Sys_UpdateChecker_Shutdown()
{
    updateChecker.Shutdown();
}

UpdateChecker::UpdateChecker()
{
    lastMajor = lastMinor = lastPatch = 0;
    versionChecked                    = false;
}

UpdateChecker::~UpdateChecker() {}

void UpdateChecker::Init()
{
	com_updatecheck_enabled = Cvar_Get("com_updatecheck_enabled", "1", CVAR_ARCHIVE);
	com_updatecheck_interval = Cvar_Get("com_updatecheck_interval", "15", 0);
    Cvar_CheckRange(com_updatecheck_interval, 5, 240, qtrue);

    CheckInitClientThread();
}

void UpdateChecker::CheckInitClientThread()
{
    if (!thread) {
        if (CanHaveRequestThread()) {
            thread = new UpdateCheckerThread();
            thread->Init();
        }
    } else {
        if (!CanHaveRequestThread()) {
            Com_DPrintf("Shutting down the update checker thread\n");

            delete thread;
            thread = NULL;
        }
    }
}

bool UpdateChecker::CanHaveRequestThread() const
{
    if (!sys_net_enabled) {
        sys_net_enabled = Cvar_FindVar("net_enabled");
    }

    if (!sys_net_enabled || !sys_net_enabled->integer) {
        // Network has been disabled by a cvar
        return false;
    }

    if (!com_updatecheck_enabled->integer) {
        // Update checking has been disabled
        return false;
    }

#ifdef USE_HTTP
    return Com_IsCurlImportValid(&curlImport) ? true : false;
#else
    return false;
#endif
}

void UpdateChecker::SetLatestVersion(int major, int minor, int patch)
{
    lastMajor = major;
    lastMinor = minor;
    lastPatch = patch;

    versionChecked = true;
}

void UpdateChecker::Process()
{
    static int  lastProcessTime = 0;
    static bool hasProcessed    = false;
    const int   now             = Sys_Milliseconds();

    if (hasProcessed && (now - lastProcessTime) < 50) {
        return;
    }
    hasProcessed    = true;
    lastProcessTime = now;

    // Initialize the client thread when necessary
    CheckInitClientThread();

    std::chrono::time_point<std::chrono::steady_clock> currentTime = std::chrono::steady_clock::now();
    if (currentTime < nextMessageTime) {
        return;
    }

    if (!CheckNewVersion()) {
        return;
    }

    Com_Printf(
        "New release v%d.%d.%d published *\\(^ o ^)/*. Your current version is v%s. See www.openmohaa.org\n",
        lastMajor,
        lastMinor,
        lastPatch,
        PRODUCT_VERSION_NUMBER_STRING
    );

    nextMessageTime = currentTime + std::chrono::milliseconds(Q_max(1, com_updatecheck_interval->integer) * 60 * 1000);
}

void UpdateChecker::Shutdown()
{
    if (thread) {
        delete thread;
        thread = NULL;
    }
}

bool UpdateChecker::CheckNewVersion() const
{
    if (!versionChecked) {
        return false;
    }

    if (lastMajor > PRODUCT_VERSION_MAJOR) {
        return true;
    } else if (lastMajor < PRODUCT_VERSION_MAJOR) {
        return false;
    }

    if (lastMinor > PRODUCT_VERSION_MINOR) {
        return true;
    } else if (lastMinor < PRODUCT_VERSION_MINOR) {
        return false;
    }

    if (lastPatch > PRODUCT_VERSION_PATCH) {
        return true;
    }

    return false;
}

bool UpdateChecker::CheckNewVersion(int& major, int& minor, int& patch) const
{
    if (!CheckNewVersion()) {
        return false;
    }

    major = lastMajor;
    minor = lastMinor;
    patch = lastPatch;

    return true;
}

UpdateCheckerThread::UpdateCheckerThread()
{
    handle                = NULL;
    osThread              = NULL;
    requestThreadIsActive = qfalse;
    shouldBeActive        = qfalse;
}

UpdateCheckerThread::~UpdateCheckerThread()
{
    Shutdown();
}

void UpdateCheckerThread::Init()
{
    shouldBeActive        = qtrue;
    requestThreadIsActive = qtrue;

    osThread = new std::thread(&UpdateCheckerThread::RequestThread, this);
}

void UpdateCheckerThread::Shutdown()
{
    if (!shouldBeActive) {
        return;
    }

    shouldBeActive = qfalse;

    if (osThread) {
        // Notify and shutdown the thread
        {
            // Wait until the request thread is ready
            std::lock_guard<std::mutex> l(clientWakeMutex);
            clientWake.notify_all();
        }

        // Wait for the thread to exit
        osThread->join();

        delete osThread;
        osThread = NULL;
    }
}

bool UpdateCheckerThread::IsRoutineActive() const
{
    return requestThreadIsActive;
}

void UpdateCheckerThread::InitClient()
{
#ifdef USE_HTTP
    CURLcode result;

    if (!Com_IsCurlImportValid(&curlImport)) {
        Com_DPrintf("Couldn't load cURL.\n");
        return;
    }

    assert(!handle);

    handle = curlImport.qcurl_easy_init();
    if (!handle) {
        Com_DPrintf("Failed to create curl client\n");
        return;
    }

    result = curlImport.qcurl_easy_setopt(
        handle, CURLOPT_URL, "https://api.github.com/repos/openmoh/openmohaa/releases/latest"
    );

    if (result != CURLE_OK) {
        Com_DPrintf("Failed to set curl URL: %s\n", curlImport.qcurl_easy_strerror(result));
        curlImport.qcurl_easy_cleanup(handle);
        handle = NULL;
        return;
    }

    curlImport.qcurl_easy_setopt(handle, CURLOPT_USERAGENT, "curl");
    curlImport.qcurl_easy_setopt(handle, CURLOPT_TIMEOUT, 15);
#else
    Com_DPrintf("Project was compiled without libcurl, will not check for updates\n");
#endif
}

void UpdateCheckerThread::ShutdownClient()
{
#ifdef USE_HTTP
    if (!handle) {
        return;
    }

    curlImport.qcurl_easy_cleanup(handle);
    handle = NULL;
#endif
}

bool UpdateCheckerThread::ParseVersionNumber(const char *value, int& major, int& minor, int& patch) const
{
    const char *p  = value;
    const char *pn = value;

    if (*p != 'v') {
        return false;
    }

    //
    // Parse the major number
    //
    p++;
    for (pn = p; *pn && *pn != '.'; pn++) {};

    if (*pn != '.') {
        return false;
    }

    major = std::stoi(std::string(p, pn - p));

    //
    // Parse the minor number
    //
    p = pn + 1;
    for (pn = p; *pn && *pn != '.'; pn++) {};

    if (*pn != '.') {
        return false;
    }

    minor = std::stoi(std::string(p, pn - p));

    //
    // Parse the patch number
    //
    p = pn + 1;
    for (pn = p; *pn && *pn != '.'; pn++) {};

    if (*pn) {
        return false;
    }

    patch = std::stoi(std::string(p, pn - p));

    return true;
}

// It shouldn't be possible to receive responses that high from the API
// 4MB
static constexpr unsigned int MAX_BUFFER_SIZE = 4 * 1024 * 1024;

struct WriteCallbackData {
    WriteCallbackData()
    {
        // Reserve a buffer of 64KB
        buffer.reserve(64 * 1024);
    }

    const char *GetData() const { return buffer.data(); }

    size_t GetSize() const { return buffer.size(); }

    std::string buffer;
};

#ifdef USE_HTTP
static bool ExtractTopLevelJsonString(const char *json, size_t len, const char *key, std::string& out)
{
    if (!json || !key) { return false; }

    size_t i          = 0;
    auto   isWs       = [](char c) { return c == ' ' || c == '\t' || c == '\r' || c == '\n'; };
    auto   isDigit    = [](char c) { return c >= '0' && c <= '9'; };
    auto   skipWs     = [&]() { while (i < len && isWs(json[i])) { i++; } };
    auto   isDelim    = [&](size_t p) { return p >= len || isWs(json[p]) || json[p] == ',' || json[p] == '}' || json[p] == ']'; };
    auto   skipDigits = [&]() {
        size_t s = i;
        while (i < len && isDigit(json[i])) { i++; }
        return i > s;
    };
    auto parseHex4 = [&](uint32_t& code) -> bool {
        if (i + 4 > len) { return false; }
        code = 0;
        for (int k = 0; k < 4; k++) {
            char c = json[i++];
            int  d = (c >= '0' && c <= '9') ? (c - '0')
                   : (c >= 'a' && c <= 'f') ? (c - 'a' + 10)
                   : (c >= 'A' && c <= 'F') ? (c - 'A' + 10) : -1;
            if (d < 0) { return false; }
            code = (code << 4) | static_cast<uint32_t>(d);
        }
        return true;
    };

    auto parseString = [&](std::string *dst) -> bool {
        if (i >= len || json[i] != '"') { return false; }
        i++;
        if (dst) { dst->clear(); }
        while (i < len) {
            unsigned char c = static_cast<unsigned char>(json[i++]);
            if (c == '"') { return true; }
            if (c < 0x20) { return false; }
            if (c != '\\') {
                if (dst) { dst->push_back(static_cast<char>(c)); }
                continue;
            }
            if (i >= len) { return false; }
            char esc = json[i++];
            if (esc == 'u') {
                uint32_t cp = 0, lo = 0;
                if (!parseHex4(cp)) { return false; }
                if (cp >= 0xD800 && cp <= 0xDBFF) {
                    if (i + 2 > len || json[i] != '\\' || json[i + 1] != 'u') { return false; }
                    i += 2;
                    if (!parseHex4(lo) || lo < 0xDC00 || lo > 0xDFFF) { return false; }
                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
                    return false;
                }
                if (dst) {
                    if (cp <= 0x7F) {
                        dst->push_back(static_cast<char>(cp));
                    } else if (cp <= 0x7FF) {
                        dst->append({static_cast<char>(0xC0 | (cp >> 6)), static_cast<char>(0x80 | (cp & 0x3F))});
                    } else if (cp <= 0xFFFF) {
                        dst->append({static_cast<char>(0xE0 | (cp >> 12)), static_cast<char>(0x80 | ((cp >> 6) & 0x3F)),
                                     static_cast<char>(0x80 | (cp & 0x3F))});
                    } else {
                        dst->append({static_cast<char>(0xF0 | (cp >> 18)), static_cast<char>(0x80 | ((cp >> 12) & 0x3F)),
                                     static_cast<char>(0x80 | ((cp >> 6) & 0x3F)), static_cast<char>(0x80 | (cp & 0x3F))});
                    }
                }
                continue;
            }
            static constexpr char kFrom[] = "\"\\/bfnrt", kTo[] = "\"\\/\b\f\n\r\t";
            const char           *hit = esc ? std::strchr(kFrom, esc) : nullptr;
            if (!hit) { return false; }
            if (dst) { dst->push_back(kTo[hit - kFrom]); }
        }
        return false;
    };

    auto skipPrimitive = [&]() -> bool {
        for (const char *lit : {"true", "false", "null"}) {
            size_t n = std::strlen(lit);
            if (i + n <= len && std::memcmp(json + i, lit, n) == 0) {
                i += n;
                return isDelim(i);
            }
        }
        if (i >= len || (json[i] != '-' && !isDigit(json[i]))) { return false; }
        if (json[i] == '-') { i++; }
        if (i < len && json[i] == '0') { i++; } else if (!skipDigits()) { return false; }
        if (i < len && json[i] == '.') { i++; if (!skipDigits()) { return false; } }
        if (i < len && (json[i] == 'e' || json[i] == 'E')) {
            i++;
            if (i < len && (json[i] == '+' || json[i] == '-')) { i++; }
            if (!skipDigits()) { return false; }
        }
        return isDelim(i);
    };

    auto skipValue = [&]() -> bool {
        if (i >= len) { return false; }
        if (json[i] == '"') { return parseString(nullptr); }
        if (json[i] != '{' && json[i] != '[') { return skipPrimitive(); }
        std::string stack(1, json[i++] == '{' ? '}' : ']');
        while (!stack.empty()) {
            if (i >= len) { return false; }
            char ch = json[i];
            if (ch == '"') {
                if (!parseString(nullptr)) { return false; }
            } else if (ch == '{' || ch == '[') {
                stack.push_back(ch == '{' ? '}' : ']');
                i++;
            } else if (ch == '}' || ch == ']') {
                if (stack.back() != ch) { return false; }
                stack.pop_back();
                i++;
            } else if (isWs(ch) || ch == ':' || ch == ',') {
                i++;
            } else if (!skipPrimitive()) {
                return false;
            }
        }
        return true;
    };

    skipWs();
    if (i >= len || json[i] != '{') { return false; }
    i++;
    skipWs();
    if (i < len && json[i] == '}') { return false; }

    bool        found = false;
    std::string matchedValue, memberKey;
    while (i < len) {
        if (!parseString(&memberKey)) { return false; }
        skipWs();
        if (i >= len || json[i] != ':') { return false; }
        i++;
        skipWs();
        if (i >= len) { return false; }

        if (memberKey == key && json[i] == '"') {
            if (!parseString(&matchedValue)) { return false; }
            found = true;
        } else {
            if (memberKey == key) { found = false; }
            if (!skipValue()) { return false; }
        }

        skipWs();
        if (i >= len) { return false; }
        if (json[i] == ',') {
            i++;
            skipWs();
            continue;
        }
        if (json[i] == '}') {
            i++;
            skipWs();
            if (i != len) { return false; }
            if (found) { out = std::move(matchedValue); }
            return found;
        }
        return false;
    }
    return false;
}

size_t WriteCallback(char *contents, size_t size, size_t nmemb, void *userp)
{
    WriteCallbackData *callbackData = (WriteCallbackData *)userp;

    size_t responseSize = size * nmemb;
    if (callbackData->GetSize() + responseSize + 1 > MAX_BUFFER_SIZE) {
        return CURL_WRITEFUNC_ERROR;
    }

    callbackData->buffer.append(contents, responseSize);

    return responseSize;
}
#endif

void UpdateCheckerThread::DoRequest()
{
#ifdef USE_HTTP
    CURLcode          result;
    WriteCallbackData callbackData;

    curlImport.qcurl_easy_setopt(handle, CURLOPT_WRITEFUNCTION, &WriteCallback);
    curlImport.qcurl_easy_setopt(handle, CURLOPT_WRITEDATA, &callbackData);
    curlImport.qcurl_easy_setopt(handle, CURLOPT_MAXFILESIZE, MAX_BUFFER_SIZE);

    struct curl_slist *list = NULL;

    list = curlImport.qcurl_slist_append(list, "Accept: application/vnd.github+json");
    list = curlImport.qcurl_slist_append(list, "X-GitHub-Api-Version: 2022-11-28");
    curlImport.qcurl_easy_setopt(handle, CURLOPT_HTTPHEADER, list);

    result = curlImport.qcurl_easy_perform(handle);
    curlImport.qcurl_slist_free_all(list);

    if (result != CURLE_OK) {
        return;
    }

    std::string tagName;
    if (!ExtractTopLevelJsonString(callbackData.GetData(), callbackData.GetSize(), "tag_name", tagName)) {
        return;
    }

    try {
        int major = 0, minor = 0, patch = 0;
        if (tagName.find('\0') == std::string::npos
            && ParseVersionNumber(tagName.c_str(), major, minor, patch)) {
            updateChecker.SetLatestVersion(major, minor, patch);
        }
    } catch (const std::exception&) {}
#endif
}

void UpdateCheckerThread::RequestThread()
{
    // Initialize the curl client
    InitClient();

    while (handle && shouldBeActive) {
        std::unique_lock<std::mutex> l(clientWakeMutex);
        DoRequest();

        const std::chrono::seconds interval = std::chrono::seconds(Q_max(1, com_updatecheck_interval->integer) * 60);

        clientWake.wait_for(l, interval);
    }

    ShutdownClient();

    requestThreadIsActive = qfalse;
}
