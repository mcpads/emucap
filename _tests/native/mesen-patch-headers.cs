#:property PublishAot=false
#:property TreatWarningsAsErrors=true

// Run with the .NET 10 SDK against a trusted adapter build.
// dotnet run --file _tests/native/mesen-patch-headers.cs -- path/to/Mesen.dll
using System.Reflection;
using System.Text;

if (args.Length != 1) throw new ArgumentException("Expected the path to Mesen.dll");
var assembly = Assembly.LoadFrom(Path.GetFullPath(args[0]));
var detect = assembly.GetType("Mesen.Utilities.LoadRomHelper", throwOnError: true)!
    .GetMethod("IsPatchFile", BindingFlags.Static | BindingFlags.NonPublic)
    ?? throw new MissingMethodException("Mesen.Utilities.LoadRomHelper.IsPatchFile");

var cases = new (string Prefix, bool Expected)[] {
    ("", false), ("P", false), ("PATC", false), ("PATCX", false),
    ("PATCH", true), ("PATCH\0", true), ("patch", false),
    ("UP", false), ("UPS", false), ("UPS1", true), ("UPS10", true),
    ("BPS", false), ("BPS0", false), ("BPS1", true), ("BPS1\0", true),
    ("NES\u001a", false)
};
var dir = Directory.CreateTempSubdirectory("mesen-headers-");
try {
    var file = Path.Combine(dir.FullName, "probe.bin");
    foreach (var (prefix, expected) in cases) {
        File.WriteAllBytes(file, Encoding.ASCII.GetBytes(prefix));
        if (detect.Invoke(null, [file]) is not bool actual || actual != expected)
            throw new InvalidDataException($"Wrong patch detection for {Convert.ToHexString(File.ReadAllBytes(file))}");
    }
} finally {
    dir.Delete(recursive: true);
}
Console.WriteLine($"{cases.Length} patch header checks passed");
