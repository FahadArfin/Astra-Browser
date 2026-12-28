// Standalone verifier for the ordinary Astra executable in a disposable Windows VM.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#define UNICODE
#define _UNICODE
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <windows.h>
#include <aclapi.h>
#include <objbase.h>
#include <sddl.h>
#include <tlhelp32.h>
#include <winver.h>

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdio>
#include <cwchar>
#include <initializer_list>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <utility>
#include <vector>

#pragma comment(lib, "advapi32.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "user32.lib")
#pragma comment(lib, "version.lib")
#pragma comment(lib, "ws2_32.lib")

namespace {
struct Failure {
    const wchar_t* step;
    DWORD error;
};

void check(bool condition, PCWSTR step);
void progress(PCWSTR stage);

void require(bool ok, const wchar_t* step) {
    if (!ok) throw Failure{step, GetLastError()};
}

struct Handle {
    HANDLE value = nullptr;
    ~Handle() { if (value && value != INVALID_HANDLE_VALUE) CloseHandle(value); }
    Handle() = default;
    explicit Handle(HANDLE handle) : value(handle) {}
    Handle(const Handle&) = delete;
    Handle& operator=(const Handle&) = delete;
};

struct Descriptor {
    PSECURITY_DESCRIPTOR value = nullptr;
    explicit Descriptor(const std::wstring& sddl) {
        require(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.c_str(), SDDL_REVISION_1, &value, nullptr), L"convert security descriptor");
    }
    ~Descriptor() { LocalFree(value); }
    SECURITY_ATTRIBUTES attributes() const {
        return {sizeof(SECURITY_ATTRIBUTES), value, FALSE};
    }
};

std::vector<BYTE> token_info(HANDLE token, TOKEN_INFORMATION_CLASS kind) {
    DWORD size = 0;
    SetLastError(ERROR_SUCCESS);
    require(!GetTokenInformation(token, kind, nullptr, 0, &size) &&
            GetLastError() == ERROR_INSUFFICIENT_BUFFER && size != 0, L"size token query");
    std::vector<BYTE> bytes(size);
    require(GetTokenInformation(token, kind, bytes.data(), size, &size), L"query token");
    return bytes;
}

DWORD token_dword(HANDLE token, TOKEN_INFORMATION_CLASS kind) {
    DWORD value = 0;
    DWORD size = 0;
    require(GetTokenInformation(token, kind, &value, sizeof(value), &size) &&
            size == sizeof(value), L"query token DWORD");
    return value;
}

std::wstring sid_string(PSID sid) {
    wchar_t* value = nullptr;
    require(ConvertSidToStringSidW(sid, &value), L"format SID");
    const std::wstring string(value);
    LocalFree(value);
    return string;
}

std::wstring user_sid(HANDLE token) {
    const auto bytes = token_info(token, TokenUser);
    return sid_string(reinterpret_cast<const TOKEN_USER*>(bytes.data())->User.Sid);
}

std::wstring integrity_sid(HANDLE token) {
    const auto bytes = token_info(token, TokenIntegrityLevel);
    return sid_string(reinterpret_cast<const TOKEN_MANDATORY_LABEL*>(bytes.data())->Label.Sid);
}

struct Sid {
    PSID value = nullptr;
    explicit Sid(PCWSTR string) {
        require(ConvertStringSidToSidW(string, &value), L"parse SID");
    }
    ~Sid() { LocalFree(value); }
};

constexpr std::array<PCWSTR, 3> restriction_ids = {
    L"S-1-1-0", L"S-1-5-32-545", L"S-1-5-12" // Everyone, Users, Restricted Code
};

LUID traverse_privilege() {
    LUID traverse{};
    require(LookupPrivilegeValueW(nullptr, SE_CHANGE_NOTIFY_NAME, &traverse),
            L"resolve traversal privilege");
    return traverse;
}

bool same_luid(LUID left, LUID right) {
    return left.LowPart == right.LowPart && left.HighPart == right.HighPart;
}

bool is_member_of_group(HANDLE token, PCWSTR group_sid) {
    const Sid expected(group_sid);
    const auto entries = token_info(token, TokenGroups);
    const auto* groups = reinterpret_cast<const TOKEN_GROUPS*>(entries.data());
    for (DWORD i = 0; i < groups->GroupCount; ++i) {
        if (EqualSid(expected.value, groups->Groups[i].Sid)) return true;
    }
    return false;
}

bool has_expected_restrictions(HANDLE token) {
    const auto entries = token_info(token, TokenRestrictedSids);
    const auto* groups = reinterpret_cast<const TOKEN_GROUPS*>(entries.data());
    if (groups->GroupCount != restriction_ids.size()) return false;
    for (const auto* expected : restriction_ids) {
        const Sid sid(expected);
        bool found = false;
        for (DWORD i = 0; i < groups->GroupCount; ++i) {
            found |= EqualSid(sid.value, groups->Groups[i].Sid) != FALSE;
        }
        if (!found) return false;
    }
    return true;
}

void attest_token(HANDLE process, HANDLE source) {
    Handle token;
    require(OpenProcessToken(process, TOKEN_QUERY, &token.value), L"open restricted process token");
    check(token_dword(token.value, TokenType) == TokenPrimary &&
            token_dword(token.value, TokenElevation) == 0 &&
            token_dword(token.value, TokenUIAccess) == 0 &&
            token_dword(token.value, TokenSessionId) == token_dword(source, TokenSessionId) &&
            (token_dword(token.value, TokenMandatoryPolicy) & TOKEN_MANDATORY_POLICY_NO_WRITE_UP) &&
            user_sid(token.value) == user_sid(source) &&
            integrity_sid(token.value) == L"S-1-16-4096" &&
            IsTokenRestricted(token.value), L"attest restricted process token");
    check(has_expected_restrictions(token.value), L"attest exact token restricting SIDs");

    const Sid admin(L"S-1-5-32-544");
    const auto group_bytes = token_info(token.value, TokenGroups);
    const auto* groups = reinterpret_cast<const TOKEN_GROUPS*>(group_bytes.data());
    for (DWORD i = 0; i < groups->GroupCount; ++i) {
        const auto& entry = groups->Groups[i];
        if (EqualSid(admin.value, entry.Sid)) {
            check((entry.Attributes & (SE_GROUP_ENABLED | SE_GROUP_USE_FOR_DENY_ONLY)) ==
                    SE_GROUP_USE_FOR_DENY_ONLY, L"attest Administrators deny-only SID");
        }
    }

    const auto traverse = traverse_privilege();
    const auto priv_bytes = token_info(token.value, TokenPrivileges);
    const auto* privileges = reinterpret_cast<const TOKEN_PRIVILEGES*>(priv_bytes.data());
    for (DWORD i = 0; i < privileges->PrivilegeCount; ++i) {
        check(same_luid(privileges->Privileges[i].Luid, traverse),
                L"attest absence of privileges other than directory traversal");
    }
}

void restrict_token(HANDLE source, Handle& restricted) {
    const Sid world(restriction_ids[0]), users(restriction_ids[1]), code(restriction_ids[2]);
    SID_AND_ATTRIBUTES restrictions[] = {{world.value, 0}, {users.value, 0}, {code.value, 0}};
    const Sid admin(L"S-1-5-32-544");
    SID_AND_ATTRIBUTES deny[] = {{admin.value, 0}};
    const auto traverse = traverse_privilege();
    const auto priv_bytes = token_info(source, TokenPrivileges);
    const auto* privileges = reinterpret_cast<const TOKEN_PRIVILEGES*>(priv_bytes.data());
    std::vector<LUID_AND_ATTRIBUTES> remove;
    for (DWORD i = 0; i < privileges->PrivilegeCount; ++i) {
        const auto& privilege = privileges->Privileges[i];
        if (!same_luid(privilege.Luid, traverse)) remove.push_back({privilege.Luid, 0});
    }
    require(CreateRestrictedToken(source, 0, 1, deny, static_cast<DWORD>(remove.size()),
                                  remove.empty() ? nullptr : remove.data(),
                                  3, restrictions, &restricted.value),
            L"create restricted token");
    const Sid low(L"S-1-16-4096");
    TOKEN_MANDATORY_LABEL label{{low.value, SE_GROUP_INTEGRITY}};
    require(SetTokenInformation(restricted.value, TokenIntegrityLevel, &label,
                                sizeof(label) + GetLengthSid(low.value)), L"set low integrity");
}

struct Station {
    HWINSTA value = nullptr;
    ~Station() { if (value) CloseWindowStation(value); }
};

struct Desktop {
    HDESK value = nullptr;
    ~Desktop() { if (value) CloseDesktop(value); }
};

struct ObserverDesktop {
    const HWINSTA original_station = GetProcessWindowStation();
    const HDESK original_desktop = GetThreadDesktop(GetCurrentThreadId());

    ObserverDesktop(HWINSTA station, HDESK desktop) {
        check(original_station && original_desktop, L"identify the original observer desktop");
        require(SetProcessWindowStation(station), L"select the private station for observation");
        if (!SetThreadDesktop(desktop)) {
            const DWORD error = GetLastError();
            SetProcessWindowStation(original_station);
            throw Failure{L"attach the observer to the private fixture desktop", error};
        }
    }

    ~ObserverDesktop() {
        if (SetProcessWindowStation(original_station)) SetThreadDesktop(original_desktop);
    }
};

struct Attributes {
    std::vector<BYTE> storage;
    LPPROC_THREAD_ATTRIBUTE_LIST value = nullptr;
    ~Attributes() { if (value) DeleteProcThreadAttributeList(value); }
};

constexpr DWORD label_policy = SYSTEM_MANDATORY_LABEL_NO_READ_UP |
    SYSTEM_MANDATORY_LABEL_NO_WRITE_UP | SYSTEM_MANDATORY_LABEL_NO_EXECUTE_UP;

void check(bool condition, PCWSTR step) {
    if (!condition) throw Failure{step, ERROR_INVALID_DATA};
}

bool valid(HANDLE object) { return object && object != INVALID_HANDLE_VALUE; }

std::wstring final_path(HANDLE object) {
    wchar_t path[MAX_PATH + 4]{};
    const DWORD size = GetFinalPathNameByHandleW(object, path, _countof(path), FILE_NAME_NORMALIZED);
    require(size && size < _countof(path), L"resolve final local path");
    const std::wstring result(path, size);
    check(result.size() >= 7 && result.substr(0, 4) == L"\\\\?\\" &&
          result[5] == L':' && result[6] == L'\\', L"require local drive path");
    return result.substr(4);
}

void check_path(HANDLE object, const std::wstring& path, bool directory) {
    BY_HANDLE_FILE_INFORMATION info{};
    require(GetFileInformationByHandle(object, &info), L"query staged object");
    check((info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) == 0 &&
          ((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) == directory &&
          (directory || info.nNumberOfLinks == 1) &&
          _wcsicmp(final_path(object).c_str(), path.c_str()) == 0, L"reject redirected staged object");
}

std::wstring local_path(PCWSTR input) {
    wchar_t path[MAX_PATH]{};
    const DWORD size = GetFullPathNameW(input, _countof(path), path, nullptr);
    require(size && size < _countof(path), L"normalize input path");
    check(size > 3 && path[1] == L':' && path[2] == L'\\' &&
          std::wcschr(path + 2, L':') == nullptr, L"require ordinary drive path");
    const std::wstring root(path, 3);
    check(GetDriveTypeW(root.c_str()) == DRIVE_FIXED, L"require fixed drive");
    wchar_t filesystem[32]{};
    require(GetVolumeInformationW(root.c_str(), nullptr, 0, nullptr, nullptr, nullptr,
                                 filesystem, _countof(filesystem)), L"read volume type");
    check(_wcsicmp(filesystem, L"NTFS") == 0, L"require NTFS security descriptors");
    return path;
}

void make_dir(const std::wstring& path, const Descriptor& policy) {
    auto attributes = policy.attributes();
    require(CreateDirectoryW(path.c_str(), &attributes), L"create disposable directory");
}

void stage_image(HANDLE input, const std::wstring& target, const Descriptor& policy) {
    auto attributes = policy.attributes();
    const Handle output(CreateFileW(target.c_str(), GENERIC_WRITE, 0, &attributes, CREATE_NEW,
                                    FILE_ATTRIBUTE_NORMAL, nullptr));
    require(valid(output.value), L"create medium-integrity Astra image");
    std::array<BYTE, 65536> buffer{};
    DWORD read = 0;
    do {
        require(ReadFile(input, buffer.data(), static_cast<DWORD>(buffer.size()), &read, nullptr),
                L"read reviewed Astra image");
        DWORD written = 0;
        require(WriteFile(output.value, buffer.data(), read, &written, nullptr) && written == read,
                L"write reviewed Astra image");
    } while (read);
    require(FlushFileBuffers(output.value), L"flush staged Astra image");
}

void reject_alternate_streams(const std::wstring& path) {
    WIN32_FIND_STREAM_DATA stream{};
    const HANDLE search = FindFirstStreamW(path.c_str(), FindStreamInfoStandard, &stream, 0);
    require(valid(search), L"enumerate reviewed image streams");
    const bool unnamed = std::wcscmp(stream.cStreamName, L"::$DATA") == 0;
    const BOOL more = FindNextStreamW(search, &stream);
    const DWORD error = GetLastError();
    FindClose(search);
    check(unnamed && !more && error == ERROR_HANDLE_EOF, L"require image with only its unnamed data stream");
}

// Inspect only the label from an independently held handle.
bool has_label(HANDLE object, PSID expected, DWORD mask, PCWSTR step, bool file = false) {
    struct FileDescriptor {
        PSECURITY_DESCRIPTOR value = nullptr;
        ~FileDescriptor() { if (value) LocalFree(value); }
    } file_descriptor;
    std::vector<DWORD> bytes;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    if (file) {
        const DWORD error = GetSecurityInfo(object, SE_FILE_OBJECT, LABEL_SECURITY_INFORMATION,
                                nullptr, nullptr, nullptr, nullptr, &file_descriptor.value);
        if (error != ERROR_SUCCESS) throw Failure{step, error};
        descriptor = file_descriptor.value;
    } else {
        DWORD length = 0;
        SetLastError(ERROR_SUCCESS);
        const BOOL queried = GetKernelObjectSecurity(object, LABEL_SECURITY_INFORMATION, nullptr, 0, &length);
        if (!queried && GetLastError() != ERROR_INSUFFICIENT_BUFFER) throw Failure{step, GetLastError()};
        check(!queried && length != 0, step);
        bytes.resize((static_cast<size_t>(length) + sizeof(DWORD) - 1) / sizeof(DWORD));
        descriptor = bytes.data();
        require(GetKernelObjectSecurity(object, LABEL_SECURITY_INFORMATION, descriptor, length, &length), step);
    }
    PACL acl = nullptr;
    BOOL present = FALSE, defaulted = FALSE;
    require(GetSecurityDescriptorSacl(descriptor, &present, &acl, &defaulted), step);
    if (!present || !acl) return false;
    unsigned labels = 0;
    bool matches = false;
    for (DWORD i = 0; i < acl->AceCount; ++i) {
        LPVOID entry = nullptr;
        require(GetAce(acl, i, &entry), step);
        const auto* header = static_cast<ACE_HEADER*>(entry);
        if (header->AceType != SYSTEM_MANDATORY_LABEL_ACE_TYPE) continue;
        auto* ace = static_cast<SYSTEM_MANDATORY_LABEL_ACE*>(entry);
        check(header->AceSize >= sizeof(SYSTEM_MANDATORY_LABEL_ACE) && IsValidSid(&ace->SidStart), step);
        matches = EqualSid(&ace->SidStart, expected) && (ace->Mask & mask) == mask;
        ++labels;
    }
    check(labels <= 1, step);
    return labels == 1 && matches;
}

void check_label(HANDLE object, PSID expected, DWORD mask, PCWSTR step, bool file = false) {
    check(has_label(object, expected, mask, step, file), step);
}

void attest_suspended_token_label(HANDLE process, PSID low, const std::wstring& native_label) {
    constexpr PCWSTR attest = L"attest suspended Astra token-object label";
    {
        Handle token;
        require(OpenProcessToken(process, READ_CONTROL, &token.value), L"open suspended Astra token label");
        if (has_label(token.value, low, label_policy, attest)) return;
    }
    {
        // Process creation can assign a new token object with its own security descriptor.
        // Set only the required label on that object while the process is still suspended.
        Handle token;
        require(OpenProcessToken(process, WRITE_OWNER, &token.value), L"open suspended Astra token for labeling");
        const Descriptor label(native_label);
        require(SetKernelObjectSecurity(token.value, LABEL_SECURITY_INFORMATION, label.value),
                L"apply suspended Astra token-object label");
    }
    Handle token;
    require(OpenProcessToken(process, READ_CONTROL, &token.value), L"reopen suspended Astra token label");
    check_label(token.value, low, label_policy, attest);
}

struct TokenOpenErrors {
    DWORD read_control;
    DWORD query;
};

TokenOpenErrors check_restricted_token_opens(HANDLE process, HANDLE restricted_primary) {
    // The existing process handle supplies the process query right, like the
    // browser's self pseudo-handle. Windows checks each new token open under
    // the exact launch identity, which has fewer rights than this launcher.
    require(ImpersonateLoggedOnUser(restricted_primary), L"enter restricted identity for token access check");
    const auto open_status = [process](DWORD access) {
        Handle token;
        return OpenProcessToken(process, access, &token.value) ? ERROR_SUCCESS : GetLastError();
    };
    const TokenOpenErrors result{open_status(READ_CONTROL), open_status(TOKEN_QUERY)};
    require(RevertToSelf(), L"leave restricted identity after token access check");
    return result;
}

void prepare_suspended_token(HANDLE process, HANDLE restricted_primary, PSID low,
                             const std::wstring& native_label, const Descriptor& token_security) {
    attest_suspended_token_label(process, low, native_label);
    auto opens = check_restricted_token_opens(process, restricted_primary);
    const auto can_recheck_after_dacl_write = [](DWORD error) {
        return error == ERROR_SUCCESS || error == ERROR_ACCESS_DENIED;
    };
    if (can_recheck_after_dacl_write(opens.read_control) && can_recheck_after_dacl_write(opens.query) &&
        (opens.read_control == ERROR_ACCESS_DENIED || opens.query == ERROR_ACCESS_DENIED)) {
        // Process creation can substitute a new token object. Apply only the
        // DACL already specified for the fixture token to its suspended copy.
        // This does not change the token's label, owner or capabilities.
        Handle token;
        require(OpenProcessToken(process, WRITE_DAC, &token.value), L"open assigned Astra token DACL for correction");
        require(SetKernelObjectSecurity(token.value, DACL_SECURITY_INFORMATION, token_security.value),
                L"restore reviewed DACL on assigned Astra token");
        Handle readback;
        require(OpenProcessToken(process, READ_CONTROL, &readback.value), L"read assigned Astra token label after DACL correction");
        check_label(readback.value, low, label_policy, L"attest assigned Astra token label after DACL correction");
        opens = check_restricted_token_opens(process, restricted_primary);
        progress(L"Reapplied the reviewed DACL to the assigned Astra token.");
    }
    if (opens.read_control != ERROR_SUCCESS) {
        throw Failure{L"open assigned Astra token for label query as restricted user", opens.read_control};
    }
    if (opens.query != ERROR_SUCCESS) {
        throw Failure{L"open assigned Astra token for token information as restricted user", opens.query};
    }
    progress(L"Verified label and query access to the assigned token as the restricted user.");
}

DWORD probe_profile_directory(const std::wstring& path, DWORD access) {
    const Handle directory(CreateFileW(path.c_str(), access,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    if (!valid(directory.value)) return GetLastError();
    FILE_ATTRIBUTE_TAG_INFO attributes{};
    if (!GetFileInformationByHandleEx(directory.value, FileAttributeTagInfo, &attributes, sizeof(attributes))) {
        return GetLastError();
    }
    if (!(attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY)) return ERROR_DIRECTORY;
    if (attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) return ERROR_INVALID_REPARSE_DATA;
    return ERROR_SUCCESS;
}

void attest_restricted_profile_access(HANDLE restricted_primary, const std::wstring& profile) {
    // Astra reads metadata on each local ancestor below the drive root. A
    // successful traversal to the final path does not establish those rights.
    std::vector<std::wstring> paths;
    for (size_t end = profile.find(L'\\', 3); end != std::wstring::npos;
         end = profile.find(L'\\', end + 1)) {
        paths.push_back(profile.substr(0, end));
    }
    paths.push_back(profile);

    require(ImpersonateLoggedOnUser(restricted_primary), L"enter restricted identity for profile access check");
    DWORD error = ERROR_SUCCESS;
    size_t depth = 0;
    for (; depth < paths.size(); ++depth) {
        const bool final = depth + 1 == paths.size();
        DWORD access = FILE_READ_ATTRIBUTES;
        if (final) access |= FILE_LIST_DIRECTORY | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;
        error = probe_profile_directory(paths[depth], access);
        if (error != ERROR_SUCCESS) break;
    }
    require(RevertToSelf(), L"leave restricted identity after profile access check");
    if (error != ERROR_SUCCESS) {
        std::wprintf(L"DIAG restricted profile depth %zu error %lu\n", depth + 1, error);
        std::fflush(stdout);
        throw Failure{L"attest restricted access to the disposable profile path", error};
    }
    progress(L"Verified restricted metadata and write access to the disposable profile path.");
}

void in_job(HANDLE process, HANDLE job, PCWSTR step) {
    BOOL member = FALSE;
    require(IsProcessInJob(process, job, &member), step);
    check(member != FALSE, step);
}

ULONGLONG started_at(HANDLE process) {
    FILETIME started{}, exited{}, kernel{}, user{};
    require(GetProcessTimes(process, &started, &exited, &kernel, &user), L"read creation time");
    ULARGE_INTEGER time{};
    time.LowPart = started.dwLowDateTime;
    time.HighPart = started.dwHighDateTime;
    return time.QuadPart;
}

struct Job {
    Handle handle;
    Job() : handle(CreateJobObjectW(nullptr, nullptr)) {
        require(valid(handle.value), L"create private job");
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        require(SetInformationJobObject(handle.value, JobObjectExtendedLimitInformation,
                    &limits, sizeof(limits)), L"configure kill-on-close job");
        limits = {};
        require(QueryInformationJobObject(handle.value, JobObjectExtendedLimitInformation,
                    &limits, sizeof(limits), nullptr), L"read job policy");
        check(limits.BasicLimitInformation.LimitFlags == JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
              L"attest exact job policy and no breakaway");
    }
    DWORD active() const {
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info{};
        require(QueryInformationJobObject(handle.value, JobObjectBasicAccountingInformation,
                    &info, sizeof(info), nullptr), L"check job process count");
        return info.ActiveProcesses;
    }
    void stop() const {
        require(TerminateJobObject(handle.value, 0), L"terminate private job");
        const ULONGLONG deadline = GetTickCount64() + 5000;
        while (active() && GetTickCount64() < deadline) Sleep(25);
        check(active() == 0, L"verify private job has no active processes");
    }
};

struct SuspendedChild {
    const Handle process;
    const Handle thread;
    explicit SuspendedChild(const PROCESS_INFORMATION& child) : process(child.hProcess), thread(child.hThread) {}
    ~SuspendedChild() {
        if (WaitForSingleObject(process.value, 0) == WAIT_TIMEOUT) {
            TerminateProcess(process.value, ERROR_INVALID_STATE);
        }
    }
};

struct Wire {
    WSADATA data{};
    Wire() { check(WSAStartup(MAKEWORD(2, 2), &data) == 0, L"initialize loopback test server"); }
    ~Wire() { WSACleanup(); }
};

struct Socket {
    SOCKET value;
    explicit Socket(SOCKET socket = INVALID_SOCKET) : value(socket) {}
    ~Socket() { if (value != INVALID_SOCKET) closesocket(value); }
    Socket(const Socket&) = delete;
    Socket& operator=(const Socket&) = delete;
};

std::string ascii_id(const std::wstring& id) {
    std::string value;
    value.reserve(id.size());
    for (wchar_t character : id) {
        check(character > 0 && character <= 127, L"validate ASCII fixture identifier");
        value.push_back(static_cast<char>(character));
    }
    return value;
}

struct Server {
    Wire wire;
    Socket listener;
    std::string challenge;
    std::string origin;
    std::string route;
    unsigned connections = 0;
    unsigned requests = 0;
    unsigned matching_requests = 0;
    bool served = false;
    Server(const std::wstring& id, const std::wstring& title_challenge)
        : listener(WSASocketW(AF_INET, SOCK_STREAM, IPPROTO_TCP, nullptr, 0, WSA_FLAG_NO_HANDLE_INHERIT)),
          challenge(ascii_id(title_challenge)),
          route("/astra-low-broker/" + ascii_id(id)) {
        check(listener.value != INVALID_SOCKET, L"open loopback socket");
        sockaddr_in address{};
        address.sin_family = AF_INET;
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        check(bind(listener.value, reinterpret_cast<sockaddr*>(&address), sizeof(address)) == 0 &&
              listen(listener.value, 10) == 0, L"listen only on IPv4 loopback");
        int bytes = sizeof(address);
        check(getsockname(listener.value, reinterpret_cast<sockaddr*>(&address), &bytes) == 0 &&
              address.sin_addr.s_addr == htonl(INADDR_LOOPBACK) && address.sin_port != 0,
              L"read listening loopback port");
        origin = "http://127.0.0.1:" + std::to_string(ntohs(address.sin_port));
    }
    void poll() {
        fd_set ready{};
        FD_SET(listener.value, &ready);
        timeval timeout{0, 50000};
        const int pending = select(0, &ready, nullptr, nullptr, &timeout);
        check(pending >= 0, L"poll loopback socket");
        if (!pending) return;
        const Socket connection(accept(listener.value, nullptr, nullptr));
        if (connection.value == INVALID_SOCKET) return;
        ++connections;
        const DWORD milliseconds = 200;
        const char* value = reinterpret_cast<const char*>(&milliseconds);
        if (setsockopt(connection.value, SOL_SOCKET, SO_RCVTIMEO, value, sizeof(milliseconds)) ||
            setsockopt(connection.value, SOL_SOCKET, SO_SNDTIMEO, value, sizeof(milliseconds))) return;
        std::string request;
        char block[2048];
        const ULONGLONG deadline = GetTickCount64() + 1000;
        while (request.size() < 8192 && request.find("\r\n\r\n") == std::string::npos &&
               GetTickCount64() < deadline) {
            const int length = recv(connection.value, block, sizeof(block), 0);
            if (length <= 0) return;
            request.append(block, static_cast<size_t>(length));
        }
        if (request.size() > 8192 || request.find("\r\n\r\n") == std::string::npos) return;
        ++requests;
        const std::string line = request.substr(0, request.find("\r\n"));
        const bool match = line == "GET " + route + " HTTP/1.1" ||
                           line == "GET " + origin + route + " HTTP/1.1";
        if (match) ++matching_requests;
        const std::string body = match ?
            "<!doctype html><html><head><meta charset=utf-8><title>Fixture loading</title></head>"
            "<body><h1>Restricted Astra fixture</h1><script nonce='" + challenge + "'>"
            "document.title=['Astra','Low Broker','" + challenge + "'].join(' ');"
            "</script></body></html>" : "";
        const std::string response = std::string(match ? "HTTP/1.1 200 OK" : "HTTP/1.1 403 Forbidden") +
            "\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n"
            "Content-Security-Policy: default-src 'none'; script-src 'nonce-" + challenge + "'\r\n"
            "Connection: close\r\nContent-Length: " + std::to_string(body.size()) + "\r\n\r\n" + body;
        size_t sent = 0;
        while (sent < response.size()) {
            const int count = send(connection.value, response.data() + sent,
                                   static_cast<int>(response.size() - sent), 0);
            if (count <= 0) return;
            sent += static_cast<size_t>(count);
        }
        served |= match;
    }
};

void progress(PCWSTR stage) {
    std::wprintf(L"%ls\n", stage);
    std::fflush(stdout);
}

std::wstring unique_id() {
    GUID guid{};
    wchar_t id[40]{};
    check(SUCCEEDED(CoCreateGuid(&guid)) && StringFromGUID2(guid, id, _countof(id)) == 39,
          L"make unique fixture ID");
    std::wstring value(id + 1, 36);
    std::transform(value.begin(), value.end(), value.begin(), [](wchar_t character) {
        return character >= L'A' && character <= L'F' ?
            static_cast<wchar_t>(character + (L'a' - L'A')) : character;
    });
    return value;
}

std::wstring process_image(HANDLE process) {
    wchar_t path[MAX_PATH]{};
    DWORD length = _countof(path);
    require(QueryFullProcessImageNameW(process, 0, path, &length), L"read active process image path");
    check(length && length < _countof(path), L"validate active process image path");
    return std::wstring(path, length);
}

void require_empty_scratch(const std::wstring& path) {
    WIN32_FIND_DATAW entry{};
    const auto pattern = path + L"\\*";
    const HANDLE search = FindFirstFileW(pattern.c_str(), &entry);
    if (!valid(search)) {
        if (GetLastError() == ERROR_FILE_NOT_FOUND) return;
        throw Failure{L"enumerate disposable scratch", GetLastError()};
    }
    bool empty = true;
    do {
        empty = std::wcscmp(entry.cFileName, L".") == 0 || std::wcscmp(entry.cFileName, L"..") == 0;
    } while (empty && FindNextFileW(search, &entry));
    const DWORD stop = GetLastError();
    FindClose(search);
    check(empty, L"require initially empty disposable scratch");
    if (stop != ERROR_NO_MORE_FILES) throw Failure{L"enumerate disposable scratch", stop};
}

void check_image_copy(HANDLE reviewed, HANDLE staged) {
    LARGE_INTEGER start{};
    require(SetFilePointerEx(reviewed, start, nullptr, FILE_BEGIN), L"rewind held reviewed image");
    std::array<BYTE, 65536> original{}, copy{};
    DWORD original_size = 0, copy_size = 0;
    do {
        require(ReadFile(reviewed, original.data(), static_cast<DWORD>(original.size()), &original_size, nullptr),
                L"read held reviewed image for comparison");
        require(ReadFile(staged, copy.data(), static_cast<DWORD>(copy.size()), &copy_size, nullptr),
                L"read held staged image for comparison");
        check(original_size == copy_size && std::equal(original.begin(), original.begin() + original_size, copy.begin()),
              L"attest exact staged image bytes");
    } while (original_size);
}

void report_startup_dialog(HWND dialog, DWORD expected_pid);

struct WindowObservation {
    DWORD pid;
    std::wstring title;
    bool visible = false;
    bool frame_seen = false;
    bool dialog_seen = false;
    bool frame_created = false;
    bool dialog_created = false;
    HWND diagnostic_dialog = nullptr;
    HWND startup_error = nullptr;
    bool read_dialogs = false;
    unsigned dialogs_read = 0;
};

BOOL CALLBACK inspect_window(HWND window, LPARAM data) {
    auto& observation = *reinterpret_cast<WindowObservation*>(data);
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    if (pid != observation.pid) return TRUE;
    wchar_t window_class[64]{};
    if (!GetClassNameW(window, window_class, _countof(window_class))) return TRUE;
    const bool visible = IsWindowVisible(window) != FALSE;
    if (std::wcscmp(window_class, L"AstraBrowserFrame") == 0) {
        observation.frame_created = true;
        if (visible) {
            wchar_t title[256]{};
            GetWindowTextW(window, title, _countof(title));
            observation.frame_seen = true;
            observation.visible |= observation.title == title;
        }
    } else if (std::wcscmp(window_class, L"#32770") == 0) {
        observation.dialog_created = true;
        if (observation.read_dialogs && observation.dialogs_read < 2) {
            // An owned dialog may be hidden or may disappear before a second
            // lookup. Attempt the bounded read while this enumeration has it.
            ++observation.dialogs_read;
            report_startup_dialog(window, observation.pid);
        }
        wchar_t title[256]{};
        GetWindowTextW(window, title, _countof(title));
        const bool astra_title = std::wcscmp(title, L"Astra Browser") == 0 || std::wcscmp(title, L"Astra") == 0;
        if (!observation.diagnostic_dialog || astra_title) observation.diagnostic_dialog = window;
        if (visible) {
            observation.dialog_seen = true;
            if (astra_title) observation.startup_error = window;
        }
    }
    return TRUE;
}

bool ordinary_path(const std::wstring& path, bool directory) {
    const DWORD attributes = GetFileAttributesW(path.c_str());
    return attributes != INVALID_FILE_ATTRIBUTES && !(attributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
           ((attributes & FILE_ATTRIBUTE_DIRECTORY) != 0) == directory;
}

void report_profile_stage(const std::wstring& profile) {
    // These disposable paths show how far native startup progressed before WebView2.
    // Existence is diagnostic evidence only and never satisfies an acceptance check.
    const auto profiles = profile + L"\\profiles";
    const auto primary = profiles + L"\\Default";
    const bool root = ordinary_path(profile + L"\\.astra-data-v1", false);
    const bool default_dir = ordinary_path(profiles, true) && ordinary_path(primary, true);
    const bool marker = default_dir && ordinary_path(primary + L"\\.astra-profile-v1", false);
    const bool lock = default_dir && ordinary_path(primary + L"\\session.lock", false);
    const bool database = default_dir && ordinary_path(primary + L"\\session.sqlite3", false);
    std::wprintf(L"DIAG profile root %u default %u marker %u lock %u database %u\n",
                 static_cast<unsigned>(root), static_cast<unsigned>(default_dir), static_cast<unsigned>(marker),
                 static_cast<unsigned>(lock), static_cast<unsigned>(database));
    const auto webview = primary + L"\\WebView2";
    const bool webview_dir = default_dir && ordinary_path(webview, true);
    const bool runtime_dir = webview_dir && ordinary_path(webview + L"\\EBWebView", true);
    std::wprintf(L"DIAG webview profile root %u runtime %u\n",
                 static_cast<unsigned>(webview_dir), static_cast<unsigned>(runtime_dir));
}

PCWSTR startup_dialog_title(HWND dialog) {
    wchar_t title[256]{};
    if (!GetWindowTextW(dialog, title, _countof(title))) return L"unreadable";
    if (std::wcscmp(title, L"Astra Browser") == 0 || std::wcscmp(title, L"Astra") == 0) return L"astra";
    if (_wcsicmp(title, L"astra.exe - Application Error") == 0) return L"application-error";
    if (_wcsicmp(title, L"astra.exe - System Error") == 0) return L"system-error";
    if (_wcsicmp(title, L"astra.exe - Bad Image") == 0) return L"bad-image";
    if (_wcsicmp(title, L"astra.exe - Entry Point Not Found") == 0) return L"entry-point-not-found";
    if (_wcsicmp(title, L"Microsoft Visual C++ Runtime Library") == 0) return L"vc-runtime";
    return L"other";
}

struct StartupMessage {
    PCWSTR category = nullptr;
    std::array<wchar_t, 9> status{};
};

StartupMessage startup_dialog_message(HWND dialog, HWND control, DWORD expected_pid) {
    if (!control || GetParent(control) != dialog) return {};
    DWORD control_pid = 0;
    GetWindowThreadProcessId(control, &control_pid);
    if (control_pid != expected_pid) return {};
    wchar_t text[512]{};
    DWORD_PTR length = 0;
    if (!SendMessageTimeoutW(control, WM_GETTEXT, _countof(text), reinterpret_cast<LPARAM>(text),
                             SMTO_BLOCK | SMTO_ABORTIFHUNG, 125, &length) ||
        length == 0 || length >= _countof(text)) return {};
    text[length] = L'\0';
    CharLowerBuffW(text, static_cast<DWORD>(length));
    // Report only a fixed-size status code rather than a raw dialog string.
    StartupMessage result{L"other"};
    for (PCWSTR code = std::wcsstr(text, L"0x"); code; code = std::wcsstr(code + 2, L"0x")) {
        if (std::wcsspn(code + 2, L"0123456789abcdef") == 8) {
            std::copy_n(code + 2, 8, result.status.begin());
            break;
        }
    }
    static constexpr std::pair<PCWSTR, PCWSTR> categories[] = {
        {L"open astra primary token for label query", L"host-token-open"},
        {L"verify astra process-object label", L"host-process-label"},
        {L"verify astra primary-token object label", L"host-token-label"},
        {L"astra could not protect the native process and token", L"host-object-policy"},
        {L"astra could not secure native module loading", L"host-loader-policy"},
        {L"astra could not verify its windows launch token", L"host-launch-token"},
        {L"unable to set the astra application identity", L"app-identity"},
        {L"could not register the browser frame", L"frame-registration"},
        {L"cannot access the astra data folder", L"profile-access"},
        {L"cannot open session lock", L"session-lock-open"},
        {L"cannot lock profile session", L"session-lock-acquire"},
        {L"could not open the browser window", L"frame-creation"},
        {L"could not create the address field", L"address-creation"},
        {L"could not disable address menu clipboard access", L"address-clipboard-policy"},
        {L"webview2 could not start", L"webview2-initialization"},
        {L"webview2 startup failed", L"webview2-startup"},
        {L"webview2 tab setup failed", L"webview2-tab-setup"},
        {L"unable to create this tab", L"webview2-tab-creation"},
        {L"0xc0000022", L"access-denied"},
        {L"0xc000007b", L"invalid-image"},
        {L"0xc0000135", L"missing-dependency"},
        {L"0xc0000139", L"missing-entry-point"},
        {L"0xc0000142", L"dll-initialization-failed"},
        {L"0xc0150002", L"side-by-side-configuration"},
        {L"vcruntime140.dll was not found", L"missing-vc-runtime"},
        {L"vcruntime140_1.dll was not found", L"missing-vc-runtime"},
        {L"msvcp140.dll was not found", L"missing-vc-runtime"},
        {L".dll was not found", L"missing-dependency"},
        {L"the code execution cannot proceed because", L"missing-dependency"},
        {L"could not be located in the dynamic link library", L"missing-entry-point"},
        {L"side-by-side configuration is incorrect", L"side-by-side-configuration"},
        {L"the application was unable to start correctly", L"application-initialization"},
    };
    for (const auto& [phrase, category] : categories) {
        if (std::wcsstr(text, phrase)) {
            result.category = category;
            break;
        }
    }
    return result;
}

void report_startup_dialog(HWND dialog, DWORD expected_pid) {
    progress(L"DIAG startup dialog read attempted.");
    DWORD dialog_pid = 0;
    SetLastError(ERROR_SUCCESS);
    const DWORD thread = GetWindowThreadProcessId(dialog, &dialog_pid);
    if (!thread || dialog_pid != expected_pid) {
        std::wprintf(L"DIAG startup dialog identity %ls error %lu\n",
                     thread ? L"changed" : L"unreadable", thread ? ERROR_SUCCESS : GetLastError());
        return;
    }
    // Astra's detail dialog uses Edit control 100. Windows message boxes use
    // Static controls. Only inspect direct, same-process controls and publish
    // fixed categories. Bound both the enumeration and the message time.
    StartupMessage message = startup_dialog_message(dialog, GetDlgItem(dialog, 100), expected_pid);
    const ULONGLONG deadline = GetTickCount64() + 500;
    HWND control = GetWindow(dialog, GW_CHILD);
    for (unsigned index = 0; control && index < 16 && GetTickCount64() < deadline &&
         (!message.category || std::wcscmp(message.category, L"other") == 0);
         ++index, control = GetWindow(control, GW_HWNDNEXT)) {
        wchar_t control_class[16]{};
        if (!GetClassNameW(control, control_class, _countof(control_class)) ||
            _wcsicmp(control_class, L"Static") != 0) continue;
        const LONG_PTR type = GetWindowLongPtrW(control, GWL_STYLE) & SS_TYPEMASK;
        if (type == SS_ICON || type == SS_BITMAP || type == SS_ENHMETAFILE) continue;
        const auto candidate = startup_dialog_message(dialog, control, expected_pid);
        if (candidate.category) message = candidate;
    }
    std::wprintf(L"DIAG startup dialog title %ls message %ls status %ls\n", startup_dialog_title(dialog),
                 message.category ? message.category : L"unreadable",
                 message.status.front() ? message.status.data() : L"none");
}

void report_primary_thread(HANDLE thread, DWORD thread_id, const WindowObservation& window) {
    const HDESK desktop = GetThreadDesktop(thread_id);
    wchar_t name[256]{};
    DWORD returned = 0;
    if (desktop && GetUserObjectInformationW(desktop, UOI_NAME, name, sizeof(name), &returned)) {
        std::wprintf(L"DIAG thread desktop %ls\n", std::wcscmp(name, L"Fixture") == 0 ? L"fixture-name" : L"other-name");
    } else {
        std::wprintf(L"DIAG thread desktop error %lu\n", GetLastError());
    }

    FILETIME started{}, exited{}, kernel{}, user{};
    if (GetThreadTimes(thread, &started, &exited, &kernel, &user)) {
        const auto milliseconds = [](const FILETIME& time) {
            ULARGE_INTEGER value{};
            value.LowPart = time.dwLowDateTime;
            value.HighPart = time.dwHighDateTime;
            return value.QuadPart / 10000;
        };
        std::wprintf(L"DIAG thread cpu kernel-ms %llu user-ms %llu\n", milliseconds(kernel), milliseconds(user));
    } else {
        std::wprintf(L"DIAG thread cpu error %lu\n", GetLastError());
    }

    WindowObservation thread_windows{window.pid, window.title};
    thread_windows.read_dialogs = true;
    SetLastError(ERROR_SUCCESS);
    const BOOL enumerated = EnumThreadWindows(thread_id, inspect_window, reinterpret_cast<LPARAM>(&thread_windows));
    const DWORD error = enumerated ? ERROR_SUCCESS : GetLastError();
    if (error) {
        std::wprintf(L"DIAG thread windows error %lu\n", error);
    } else {
        std::wprintf(L"DIAG thread windows frame %u dialog %u\n",
                     static_cast<unsigned>(thread_windows.frame_created), static_cast<unsigned>(thread_windows.dialog_created));
    }
    if (!thread_windows.dialogs_read) {
        const HWND desktop_dialog = window.startup_error ? window.startup_error : window.diagnostic_dialog;
        if (desktop_dialog) report_startup_dialog(desktop_dialog, window.pid);
    }
    std::wprintf(L"DIAG startup dialog enumeration primary %u desktop %u\n", thread_windows.dialogs_read,
                 static_cast<unsigned>(window.diagnostic_dialog != nullptr));
}

void report_startup(const Job& job, const Server& server, const WindowObservation& window,
                    const PROCESS_INFORMATION& child, const std::wstring& profile) {
    std::wprintf(L"DIAG windows frame %u dialog %u\n", static_cast<unsigned>(window.frame_seen),
                 static_cast<unsigned>(window.dialog_seen));
    std::wprintf(L"DIAG windows created frame %u dialog %u\n", static_cast<unsigned>(window.frame_created),
                 static_cast<unsigned>(window.dialog_created));
    std::wprintf(L"DIAG loopback connections %u requests %u matching %u served %u\n",
                 server.connections, server.requests, server.matching_requests, static_cast<unsigned>(server.served));
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info{};
    if (QueryInformationJobObject(job.handle.value, JobObjectBasicAccountingInformation, &info, sizeof(info), nullptr)) {
        std::wprintf(L"DIAG job active %lu total %lu\n", info.ActiveProcesses, info.TotalProcesses);
    }
    report_profile_stage(profile);
    report_primary_thread(child.hThread, child.dwThreadId, window);
    std::fflush(stdout);
}

std::set<DWORD> job_process_ids(HANDLE job) {
    struct ProcessIds {
        DWORD assigned;
        DWORD count;
        ULONG_PTR ids[64];
    } result{};
    static_assert(offsetof(ProcessIds, ids) == offsetof(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList));
    require(QueryInformationJobObject(job, JobObjectBasicProcessIdList, &result, sizeof(result), nullptr),
            L"read exact outer job process list");
    check(result.count <= _countof(result.ids) && result.count == result.assigned,
          L"attest complete job process list");
    std::set<DWORD> ids;
    for (DWORD i = 0; i < result.count; ++i) {
        check(result.ids[i] && result.ids[i] <= MAXDWORD &&
              ids.insert(static_cast<DWORD>(result.ids[i])).second, L"validate job process ID");
    }
    return ids;
}

std::map<DWORD, DWORD> snapshot_parents(const std::set<DWORD>& selected) {
    const Handle snapshot(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
    require(valid(snapshot.value), L"open system process snapshot");
    PROCESSENTRY32W entry{};
    entry.dwSize = sizeof(entry);
    require(Process32FirstW(snapshot.value, &entry), L"read first process snapshot entry");
    std::map<DWORD, DWORD> parents;
    do {
        if (selected.count(entry.th32ProcessID)) {
            parents.emplace(entry.th32ProcessID, entry.th32ParentProcessID);
        }
    } while (Process32NextW(snapshot.value, &entry));
    require(GetLastError() == ERROR_NO_MORE_FILES, L"finish process snapshot");
    return parents;
}

std::wstring installed_runtime_version(const std::wstring& path) {
    DWORD ignored = 0;
    const DWORD size = GetFileVersionInfoSizeW(path.c_str(), &ignored);
    require(size != 0, L"size observed runtime version resource");
    check(size <= 1024 * 1024, L"bound observed runtime version resource");
    std::vector<DWORD> storage((size + sizeof(DWORD) - 1) / sizeof(DWORD));
    require(GetFileVersionInfoW(path.c_str(), 0, size, storage.data()), L"read observed runtime version resource");
    LPVOID version_data = nullptr;
    UINT length = 0;
    require(VerQueryValueW(storage.data(), L"\\", &version_data, &length), L"query observed runtime version");
    check(version_data != nullptr && length >= sizeof(VS_FIXEDFILEINFO), L"validate runtime version resource");
    const auto& version = *static_cast<const VS_FIXEDFILEINFO*>(version_data);
    check(version.dwSignature == VS_FFI_SIGNATURE && HIWORD(version.dwProductVersionMS) != 0,
          L"validate runtime product version");
    const std::wstring product_version = std::to_wstring(HIWORD(version.dwProductVersionMS)) + L"." +
        std::to_wstring(LOWORD(version.dwProductVersionMS)) + L"." +
        std::to_wstring(HIWORD(version.dwProductVersionLS)) + L"." +
        std::to_wstring(LOWORD(version.dwProductVersionLS));
    const std::wstring suffix = L"\\Microsoft\\EdgeWebView\\Application\\" + product_version +
                                L"\\msedgewebview2.exe";
    check(path.size() > suffix.size() &&
          _wcsicmp(path.c_str() + path.size() - suffix.size(), suffix.c_str()) == 0,
          L"validate the observed versioned Evergreen image path");
    return product_version;
}

struct RuntimeProcess {
    Handle handle;
    DWORD pid;
    DWORD parent;
    ULONGLONG creation = 0;
    bool further_confined = false;
    explicit RuntimeProcess(HANDLE process, DWORD process_id, DWORD parent_id)
        : handle(process), pid(process_id), parent(parent_id) {}
};

bool check_runtime(HANDLE host, HANDLE job, HANDLE source) {
    const DWORD host_id = GetProcessId(host);
    const auto before = job_process_ids(job);
    check(before.count(host_id) == 1, L"find Astra in the exact job process list");
    if (before.size() < 4) return false;
    const auto parents = snapshot_parents(before);
    if (parents.size() != before.size()) return false;
    const ULONGLONG host_creation = started_at(host);
    std::vector<std::unique_ptr<RuntimeProcess>> processes;
    RuntimeProcess* broker = nullptr;
    std::wstring runtime_path;
    for (DWORD pid : before) {
        if (pid == host_id) continue;
        const HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
        if (!valid(process)) {
            const DWORD error = GetLastError();
            if (job_process_ids(job).count(pid) == 0) return false;
            throw Failure{L"open runtime job member for independent readback", error};
        }
        const auto& row = processes.emplace_back(std::make_unique<RuntimeProcess>(process, pid, parents.at(pid)));
        const DWORD state = WaitForSingleObject(process, 0);
        if (state == WAIT_OBJECT_0) return false;
        require(state == WAIT_TIMEOUT, L"check runtime job member liveness");
        check(GetProcessId(process) == pid, L"validate independently opened runtime process ID");
        in_job(process, job, L"attest runtime membership in the exact outer job");
        row->creation = started_at(process);
        check(row->creation >= host_creation, L"attest fresh runtime process creation time");
        const auto image = process_image(process);
        const auto basename = image.find_last_of(L'\\');
        check(basename != std::wstring::npos && _wcsicmp(image.c_str() + basename + 1, L"msedgewebview2.exe") == 0,
              L"require Evergreen executable for every live runtime job member");
        if (runtime_path.empty()) runtime_path = image;
        check(_wcsicmp(image.c_str(), runtime_path.c_str()) == 0, L"require one live runtime executable version");

        Handle token;
        require(OpenProcessToken(process, TOKEN_QUERY, &token.value), L"read actual runtime process token");
        const auto integrity = integrity_sid(token.value);
        check(user_sid(token.value) == user_sid(source) &&
              token_dword(token.value, TokenSessionId) == token_dword(source, TokenSessionId) &&
              token_dword(token.value, TokenType) == TokenPrimary &&
              (integrity == L"S-1-16-4096" || integrity == L"S-1-16-0") &&
              (token_dword(token.value, TokenMandatoryPolicy) & TOKEN_MANDATORY_POLICY_NO_WRITE_UP) &&
              !token_dword(token.value, TokenElevation) && !token_dword(token.value, TokenUIAccess),
              L"attest runtime account, session, low integrity and mandatory protection");
        row->further_confined = token_dword(token.value, TokenIsAppContainer) != 0 ||
            (integrity == L"S-1-16-0" && IsTokenRestricted(token.value));
        if (row->parent == host_id) {
            check(broker == nullptr, L"require one direct Evergreen browser-process candidate");
            attest_token(process, source);
            broker = row.get();
        }
    }

    if (job_process_ids(job) != before) return false;
    if (!broker) return false;
    bool confined_child = false;
    for (const auto& row : processes) {
        if (WaitForSingleObject(row->handle.value, 0) != WAIT_TIMEOUT) return false;
        if (row->parent == broker->pid && row->creation >= broker->creation && row->further_confined) {
            confined_child = true;
        }
    }
    if (!confined_child) return false;
    const auto version = installed_runtime_version(runtime_path);
    std::wprintf(L"Evergreen %ls\n", version.c_str());
    std::wprintf(L"Observed %zu live Evergreen processes in the exact outer job.\n", processes.size());
    std::fflush(stdout);
    return true;
}

void check_live_host(HANDLE process, HANDLE source, HANDLE job, PSID low) {
    check(WaitForSingleObject(process, 0) == WAIT_TIMEOUT, L"attest Astra remains live after fixture script");
    in_job(process, job, L"recheck exact live Astra job membership");
    attest_token(process, source);
    check_label(process, low, label_policy, L"recheck live Astra process label");
    Handle token;
    require(OpenProcessToken(process, TOKEN_QUERY | READ_CONTROL, &token.value), L"open live Astra token object");
    check_label(token.value, low, label_policy, L"recheck live Astra token-object label");
    PROCESS_MITIGATION_IMAGE_LOAD_POLICY images{};
    require(GetProcessMitigationPolicy(process, ProcessImageLoadPolicy, &images, sizeof(images)),
            L"read live Astra image policy");
    check(images.NoRemoteImages && images.NoLowMandatoryLabelImages && images.PreferSystem32Images,
          L"attest required live Astra image policy");
    PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY extensions{};
    require(GetProcessMitigationPolicy(process, ProcessExtensionPointDisablePolicy, &extensions, sizeof(extensions)),
            L"read live Astra extension point policy");
    check(extensions.DisableExtensionPoints, L"attest required live Astra extension point policy");
}

std::wstring env_block(const std::wstring& home, const std::wstring& windows,
                       const std::wstring& origin) {
    std::wstring result;
    const std::array<std::wstring, 9> values = {
        L"APPDATA=" + home + L"\\Roaming",
        L"LOCALAPPDATA=" + home + L"\\Local", L"PATH=" + windows + L"\\System32;" + windows,
        L"SystemDrive=" + windows.substr(0, 2), L"SystemRoot=" + windows,
        L"TEMP=" + home + L"\\Temp", L"TMP=" + home + L"\\Temp", L"USERPROFILE=" + home,
        L"WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--disable-background-networking --proxy-server=" + origin +
            L" --proxy-bypass-list=127.0.0.1"
    };
    for (const auto& value : values) {
        result += value;
        result.push_back(L'\0');
    }
    result.push_back(L'\0');
    return result;
}

void run(PCWSTR executable, PCWSTR scratch) {
    Handle source;
    // CreateRestrictedToken returns the input handle's granted access mask.
    // Request adjustment on the resulting token; never adjust the source.
    require(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT |
                TOKEN_ASSIGN_PRIMARY | READ_CONTROL, &source.value), L"open launcher token");
    check(token_dword(source.value, TokenElevation) == 0 && token_dword(source.value, TokenUIAccess) == 0 &&
          token_dword(source.value, TokenElevationType) == TokenElevationTypeDefault &&
          !is_member_of_group(source.value, L"S-1-5-32-544") &&
          !IsTokenRestricted(source.value) && integrity_sid(source.value) == L"S-1-16-8192",
          L"require a standard-account medium-integrity launcher");
    const auto source_privileges = token_info(source.value, TokenPrivileges);
    const auto* privileges = reinterpret_cast<const TOKEN_PRIVILEGES*>(source_privileges.data());
    for (PCWSTR name : {SE_ASSIGNPRIMARYTOKEN_NAME, SE_INCREASE_QUOTA_NAME, SE_TCB_NAME, SE_DEBUG_NAME}) {
        LUID forbidden{};
        require(LookupPrivilegeValueW(nullptr, name, &forbidden), L"resolve standard-account privilege exclusion");
        for (DWORD i = 0; i < privileges->PrivilegeCount; ++i) {
            check(!same_luid(forbidden, privileges->Privileges[i].Luid),
                  L"require standard account without special process or token privileges");
        }
    }

    progress(L"STANDARD medium integrity, default elevation type, Administrators SID absent.");

    const std::wstring image_path = local_path(executable);
    check(_wcsicmp(image_path.substr(image_path.find_last_of(L'\\') + 1).c_str(), L"astra.exe") == 0,
          L"require reviewed astra.exe");
    const Handle image(CreateFileW(image_path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING,
                                   FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    require(valid(image.value), L"open reviewed Astra executable");
    check_path(image.value, image_path, false);
    reject_alternate_streams(image_path);
    const std::wstring scratch_path = local_path(scratch);
    const Handle parent(CreateFileW(scratch_path.c_str(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE,
                    nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    require(valid(parent.value), L"open explicit disposable scratch directory");
    check_path(parent.value, scratch_path, true);
    require_empty_scratch(scratch_path);
    const std::wstring nonce = unique_id();
    const std::wstring challenge = unique_id();
    const std::wstring name = L"astra-low-broker-" + nonce;
    const std::wstring root = scratch_path + L"\\" + name;
    check(root.size() < 145, L"allow room for Evergreen profile paths");
    const std::wstring bin = root + L"\\bin", profile = root + L"\\profile", home = root + L"\\home";
    const std::wstring staged = bin + L"\\astra.exe";
    const std::wstring user = user_sid(source.value);
    const std::wstring medium = L"S:(ML;OICI;NW;;;ME)";
    const std::wstring low = L"S:(ML;OICI;NW;;;LW)";
    const std::wstring owned = L"D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;" + user + L")";
    const Descriptor frozen(owned + L"(A;OICI;GRGX;;;RC)" + medium);
    const Descriptor image_security(L"D:P(A;;FA;;;SY)(A;;FA;;;" + user + L")(A;;GRGX;;;RC)S:(ML;;NW;;;ME)");
    const Descriptor disposable(owned + L"(A;OICI;0x1301bf;;;RC)" + low);
    make_dir(root, frozen);
    std::wprintf(L"Disposable run root %ls\n", root.c_str());
    make_dir(bin, frozen);
    make_dir(profile, disposable);
    make_dir(home, disposable);
    make_dir(home + L"\\Local", disposable);
    make_dir(home + L"\\Roaming", disposable);
    make_dir(home + L"\\Temp", disposable);
    stage_image(image.value, staged, image_security);
    const Handle protected_image(CreateFileW(staged.c_str(), GENERIC_READ, FILE_SHARE_READ,
                nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    require(valid(protected_image.value), L"hold staged image against deletion and writes");
    check_path(protected_image.value, staged, false);
    check_image_copy(image.value, protected_image.value);
    const Sid medium_sid(L"S-1-16-8192"), low_sid(L"S-1-16-4096");
    check_label(protected_image.value, medium_sid.value, SYSTEM_MANDATORY_LABEL_NO_WRITE_UP, L"attest image label", true);
    const Handle profile_dir(CreateFileW(profile.c_str(), READ_CONTROL | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    require(valid(profile_dir.value), L"hold disposable profile directory open");
    check_path(profile_dir.value, profile, true);
    check_label(profile_dir.value, low_sid.value, SYSTEM_MANDATORY_LABEL_NO_WRITE_UP, L"attest profile label", true);

    const Descriptor station_security(L"D:P(A;;GA;;;SY)(A;;GA;;;" + user + L")(A;;GA;;;RC)S:(ML;;NW;;;LW)");
    auto station_attributes = station_security.attributes();
    const HWINSTA original = GetProcessWindowStation();
    require(original != nullptr, L"get launcher window station");
    const DWORD launcher_thread = GetCurrentThreadId();
    const HDESK original_desktop = GetThreadDesktop(launcher_thread);
    require(original_desktop != nullptr, L"get launcher desktop");
    // A standard account can ask Windows for a station named after its logon session.
    // Reject reuse, including a station already attached by a noninteractive launcher.
    Station station{CreateWindowStationW(nullptr, CWF_CREATE_ONLY, WINSTA_ALL_ACCESS, &station_attributes)};
    require(station.value != nullptr, L"create fresh private window station for standard account");
    wchar_t station_name[256]{};
    DWORD returned = 0;
    require(GetUserObjectInformationW(station.value, UOI_NAME, station_name, sizeof(station_name), &returned),
            L"query generated private window station name");
    USEROBJECTFLAGS station_flags{};
    require(GetUserObjectInformationW(station.value, UOI_FLAGS, &station_flags, sizeof(station_flags), &returned),
            L"query private station flags");
    check(station_name[0] && !(station_flags.dwFlags & WSF_VISIBLE), L"require noninteractive window station");
    require(SetProcessWindowStation(station.value), L"select private station for fixture setup");
    Desktop desktop{CreateDesktopW(L"Fixture", nullptr, nullptr, 0, GENERIC_ALL, &station_attributes)};
    const DWORD desktop_error = GetLastError();
    require(SetProcessWindowStation(original), L"restore launcher window station");
    if (GetThreadDesktop(launcher_thread) != original_desktop) {
        require(SetThreadDesktop(original_desktop), L"restore launcher desktop");
    }
    SetLastError(desktop_error);
    require(desktop.value != nullptr, L"create private desktop");
    std::wstring desktop_path = std::wstring(station_name) + L"\\Fixture";

    Handle restricted, primary;
    restrict_token(source.value, restricted);
    const std::wstring native_label = L"S:(ML;;NRNWNX;;;LW)";
    const Descriptor token_security(L"D:P(A;;GA;;;SY)(A;;0x0002000b;;;" + user +
                                    L")(A;;0x00020008;;;RC)" + native_label);
    auto token_attributes = token_security.attributes();
    require(DuplicateTokenEx(restricted.value, TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | READ_CONTROL,
                &token_attributes, SecurityImpersonation, TokenPrimary, &primary.value), L"create protected restricted primary token");
    check_label(primary.value, low_sid.value, label_policy, L"attest fresh primary-token object label");
    const Descriptor child_security(L"D:P(A;;GA;;;SY)(A;;GA;;;" + user + L")" + native_label);
    auto child_attributes = child_security.attributes();

    Job job;
    SIZE_T size = 0;
    InitializeProcThreadAttributeList(nullptr, 1, 0, &size);
    check(size != 0, L"size job startup attributes");
    Attributes attributes;
    attributes.storage.resize(size);
    auto* list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(attributes.storage.data());
    require(InitializeProcThreadAttributeList(list, 1, 0, &size), L"initialize job startup attributes");
    attributes.value = list;
    HANDLE job_list[] = {job.handle.value};
    require(UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST, job_list,
                                      sizeof(job_list), nullptr, nullptr), L"assign job at process creation");
    Server server(nonce, challenge);
    const auto to_wide = [](const std::string& value) { return std::wstring(value.begin(), value.end()); };
    const std::wstring url = to_wide(server.origin + server.route);
    std::wstring command = L"\"" + staged + L"\" --data-dir \"" + profile +
        L"\" --no-first-run --no-restore --no-address-menu-clipboard --size 800x600 " + url;
    wchar_t windows[MAX_PATH]{};
    const UINT windows_size = GetSystemWindowsDirectoryW(windows, _countof(windows));
    require(windows_size && windows_size < _countof(windows), L"resolve Windows directory");
    auto environment = env_block(home, windows, to_wide(server.origin));
    STARTUPINFOEXW startup{};
    startup.StartupInfo.cb = sizeof(startup);
    startup.StartupInfo.lpDesktop = desktop_path.data();
    startup.lpAttributeList = list;
    PROCESS_INFORMATION child{};
    require(CreateProcessAsUserW(primary.value, staged.c_str(), command.data(), &child_attributes,
                     &child_attributes, FALSE, CREATE_SUSPENDED | CREATE_NO_WINDOW |
                     EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT, environment.data(),
                     bin.c_str(), &startup.StartupInfo, &child), L"create suspended Astra under restricted token");
    const SuspendedChild launched(child);
    const auto& process = launched.process;
    const auto& thread = launched.thread;
    check_path(protected_image.value, staged, false);
    check(_wcsicmp(process_image(process.value).c_str(), staged.c_str()) == 0,
          L"attest actual Astra process uses the staged image");
    in_job(process.value, job.handle.value, L"attest exact suspended Astra job membership");
    attest_token(process.value, source.value);
    check_label(process.value, low_sid.value, label_policy, L"attest suspended Astra process label");
    prepare_suspended_token(process.value, primary.value, low_sid.value, native_label, token_security);
    attest_restricted_profile_access(primary.value, profile);
    progress(L"Suspended Astra host token, object labels and job verified.");
    // Read window state and child controls from the same noninteractive desktop
    // that Astra uses. The observer never switches the guest's input desktop.
    const ObserverDesktop observer(station.value, desktop.value);
    const DWORD suspend_count = ResumeThread(thread.value);
    require(suspend_count != static_cast<DWORD>(-1), L"resume restricted Astra");
    check(suspend_count == 1, L"attest Astra left the suspended state");

    const ULONGLONG deadline = GetTickCount64() + 45000;
    WindowObservation window{child.dwProcessId, L"Astra Low Broker " + challenge + L" \u2014 Astra"};
    bool script_observed = false;
    while (GetTickCount64() < deadline) {
        const DWORD state = WaitForSingleObject(process.value, 0);
        if (state == WAIT_OBJECT_0) {
            DWORD status = 0;
            require(GetExitCodeProcess(process.value, &status), L"read Astra startup exit code");
            report_startup(job, server, window, child, profile);
            throw Failure{L"Astra exited before live evidence", status};
        }
        require(state == WAIT_TIMEOUT, L"check Astra liveness while observing fixture");
        server.poll();
        window.visible = false;
        SetLastError(ERROR_SUCCESS);
        const BOOL enumerated = EnumDesktopWindows(desktop.value, inspect_window, reinterpret_cast<LPARAM>(&window));
        require(enumerated || GetLastError() == ERROR_SUCCESS, L"enumerate only the disposable desktop");
        if (window.startup_error) {
            report_startup(job, server, window, child, profile);
            throw Failure{L"Astra displayed a startup or runtime error on the private desktop", ERROR_INVALID_DATA};
        }
        if (!server.served || !window.visible) continue;
        if (!script_observed) {
            progress(L"Observed the scripted Astra caption on the private desktop.");
            script_observed = true;
        }
        if (check_runtime(process.value, job.handle.value, source.value)) {
            check_live_host(process.value, source.value, job.handle.value, low_sid.value);
            job.stop();
            progress(L"PASS scripted Astra caption, restricted host and runtime process job, zero remaining job processes.");
            return;
        }
    }
    report_startup(job, server, window, child, profile);
    if (script_observed) throw Failure{L"wait for complete live runtime job and token evidence", WAIT_TIMEOUT};
    if (server.served) throw Failure{L"wait for the scripted Astra caption", WAIT_TIMEOUT};
    if (!window.frame_seen && window.dialog_created && !window.dialog_seen) {
        throw Failure{L"wait for Astra startup with a hidden dialog on the fixture desktop", WAIT_TIMEOUT};
    }
    if (!window.frame_seen) throw Failure{L"wait for a visible Astra frame on the fixture desktop", WAIT_TIMEOUT};
    throw Failure{L"wait for first fixture HTTP request", WAIT_TIMEOUT};
}
}

int wmain(int argc, wchar_t** argv) {
    if (argc != 4 || std::wcscmp(argv[1], L"--disposable-fixture") != 0) {
        std::fputws(L"Usage: lowprobe --disposable-fixture REVIEWED_ASTRA_EXE EMPTY_TEST_SCRATCH_DIRECTORY\n", stderr);
        return 2;
    }
    try {
        run(argv[2], argv[3]);
        return 0;
    } catch (const Failure& failure) {
        std::fwprintf(stderr, L"%ls (%lu)\n", failure.step, failure.error);
        return 1;
    }
}
