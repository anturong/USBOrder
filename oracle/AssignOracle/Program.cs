// 0.2.7 改盘符写路径的 oracle：用真实 WmiVolumeAssigner 跑一遍固定用例序列，
// 记录每步的成功标志、文案、卷的盘符与当前逻辑盘集合。Rust 侧 assign-diff 重放同一序列比对。
// 用法: AssignOracle <输出json> [卷标识]
// 不给卷标识时默认取当前挂在 Z: 的卷。写路径需要管理员权限；非管理员时只有校验分支有意义。

using System.Management;
using System.Text.Encodings.Web;
using System.Text.Json;
using UsbDriveManager.Core.Wmi;

const string ZeroGuid = @"\\?\Volume{00000000-0000-0000-0000-000000000000}\";

var outputPath = args.Length > 0 ? args[0] : null;
var volumeId = args.Length > 1 && !string.IsNullOrWhiteSpace(args[1])
    ? args[1]
    : Environment.GetEnvironmentVariable("USBORDER_VOLUME_ID") is { Length: > 0 } fromEnv
        ? fromEnv
        : ResolveVolumeId();
if (volumeId is null)
{
    Console.Error.WriteLine("找不到挂在 Z: 的卷，请把卷标识作为第二个参数传入。");
    return 2;
}

Console.WriteLine($"目标卷: {volumeId}");
Console.WriteLine($"当前盘符: {CurrentLetter(volumeId)}");
Console.WriteLine($"管理员: {IsAdministrator()}");

var assigner = new WmiVolumeAssigner();
var results = new List<Dictionary<string, object?>>();

void Run(string id, Func<LetterAssignResult> action)
{
    LetterAssignResult result;
    try
    {
        result = action();
    }
    catch (Exception ex)
    {
        result = LetterAssignResult.Fail($"EXCEPTION {ex.GetType().Name}: {ex.Message}");
    }

    results.Add(new Dictionary<string, object?>
    {
        ["id"] = id,
        ["success"] = result.Success,
        ["message"] = result.Message,
        ["letter"] = CurrentLetter(volumeId),
        ["letters"] = PresentLetters(),
    });
    Console.WriteLine($"{id}: success={result.Success} letter={CurrentLetter(volumeId)} msg={result.Message}");
}

// 1) 纯校验分支：任何权限下结果都应确定。
Run("assign-C-Z", () => assigner.Assign('C', 'Z'));
Run("assign-y-y", () => assigner.Assign('y', 'y'));
Run("assign-Y-null", () => assigner.Assign('Y', null));
Run("assign-Y-Q", () => assigner.Assign('Y', 'Q'));
Run("assignvol-empty", () => assigner.AssignVolume("", 'Y'));
Run("assignvol-space", () => assigner.AssignVolume("   ", 'Y'));
Run("assignvol-zero", () => assigner.AssignVolume(ZeroGuid, 'Y'));
Run("assignvol-C", () => assigner.AssignVolume(volumeId, 'C'));
Run("remove-empty", () => assigner.RemoveVolume(""));
Run("remove-zero", () => assigner.RemoveVolume(ZeroGuid));

// 2) 真实写路径（需要管理员）：每一步都被下一步还原回 Z:。
Run("move-Z-to-Y", () => assigner.AssignVolume(volumeId, 'Y'));
Run("move-Y-to-Z", () => assigner.Assign('Z', 'Y'));
Run("assign-same-Z", () => assigner.AssignVolume(volumeId, 'Z'));
Run("assign-occupied-D", () => assigner.AssignVolume(volumeId, 'D'));
Run("remove-Z", () => assigner.RemoveVolume(volumeId));
Run("restore-Z", () => assigner.AssignVolume(volumeId, 'Z'));

// 安全兜底：结束后卷必须回到 Z:。
var finalLetter = CurrentLetter(volumeId);
if (finalLetter != "Z:")
{
    var current = finalLetter.TrimEnd(':');
    var recovery = current.Length == 1
        ? assigner.Assign('Z', current[0])
        : assigner.AssignVolume(volumeId, 'Z');
    Console.Error.WriteLine($"安全兜底：卷当前在 [{finalLetter}]，恢复结果 success={recovery.Success} msg={recovery.Message}");
    finalLetter = CurrentLetter(volumeId);
}
Console.WriteLine($"结束盘符: {finalLetter}");

var json = JsonSerializer.Serialize(results, new JsonSerializerOptions
{
    WriteIndented = true,
    Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping,
});

if (outputPath is null)
{
    Console.WriteLine(json);
}
else
{
    File.WriteAllText(outputPath, json);
    Console.WriteLine($"已写入 {outputPath}");
}

return finalLetter == "Z:" ? 0 : 1;

static string? ResolveVolumeId()
{
    using var searcher = new ManagementObjectSearcher(
        @"root\cimv2",
        "SELECT DeviceID FROM Win32_Volume WHERE DriveLetter='Z:'");
    using var results = searcher.Get();
    foreach (ManagementObject volume in results)
    {
        return volume["DeviceID"]?.ToString();
    }

    return null;
}

static string CurrentLetter(string volumeId)
{
    using var searcher = new ManagementObjectSearcher(
        @"root\cimv2",
        $"SELECT DriveLetter FROM Win32_Volume WHERE DeviceID=\"{volumeId.Replace("\\", "\\\\").Replace("\"", "\\\"")}\"");
    using var results = searcher.Get();
    foreach (ManagementObject volume in results)
    {
        return volume["DriveLetter"]?.ToString() ?? string.Empty;
    }

    return "MISSING";
}

static string PresentLetters()
{
    var letters = DriveInfo.GetDrives()
        .Select(drive => char.ToUpperInvariant(drive.Name[0]))
        .Where(ch => ch is >= 'A' and <= 'Z')
        .Distinct()
        .OrderBy(ch => ch)
        .ToArray();
    return new string(letters);
}

static bool IsAdministrator()
{
    using var identity = System.Security.Principal.WindowsIdentity.GetCurrent();
    var principal = new System.Security.Principal.WindowsPrincipal(identity);
    return principal.IsInRole(System.Security.Principal.WindowsBuiltInRole.Administrator);
}
