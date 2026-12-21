using System.IO.Compression;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.Json;

if (args.Length != 6) throw new ArgumentException("Expected binary, upstream, tag, commit, host API and patchset SHA-256.");
string binary = Path.GetFullPath(args[0]);
string directory = Path.GetDirectoryName(binary)!;
string assemblyPath = Path.Combine(directory, "Mesen.dll");
string core = OperatingSystem.IsMacOS() ? "MesenCore.dylib" : OperatingSystem.IsWindows() ? "MesenCore.dll" : "MesenCore.so";

string Hash(Stream source) => Convert.ToHexString(SHA256.HashData(source)).ToLowerInvariant();
string FileHash(string path) { using var file = File.OpenRead(path); return Hash(file); }

// Read the exact resource extracted by Mesen's DependencyHelper, including for release restamping.
var assembly = Assembly.LoadFile(assemblyPath);
using var resource = assembly.GetManifestResourceStream("Mesen.Dependencies.zip")
    ?? throw new InvalidDataException("No embedded Mesen.Dependencies.zip");
using var archive = new ZipArchive(resource, ZipArchiveMode.Read);
using var native = archive.Entries.Single(entry => entry.FullName == core).Open();
var metadata = new {
    upstream = args[1], tag = args[2], commit = args[3], host_api = int.Parse(args[4]),
    patchset_sha256 = args[5], binary_sha256 = FileHash(binary),
    runtime_components = new {
        managed_assembly_sha256 = FileHash(assemblyPath), native_core = core, native_core_sha256 = Hash(native)
    }
};
string output = Path.Combine(directory, "emucap-mesen-build.json");
string temporary = output + "." + Guid.NewGuid().ToString("N");
try {
    File.WriteAllText(temporary, JsonSerializer.Serialize(metadata, new JsonSerializerOptions { WriteIndented = true }) + "\n");
    File.Move(temporary, output, overwrite: true);
} finally { File.Delete(temporary); }
