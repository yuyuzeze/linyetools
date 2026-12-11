using System.IO;

namespace KikuCaption.Speech.Worker;

/// <summary>
/// Locates the Rust speech worker (<c>tools/kiku-worker/kiku-worker.exe</c>, built from
/// <c>rust/crates/kiku-worker</c>) and its whisper.cpp GGML models (<c>models/whisper-cpp</c>).
/// Model resolution mirrors
/// <c>kiku_asr::resolve_model</c> so both sides agree on whether a model is usable.
/// </summary>
public static class NativeWhisperWorker
{
    public const string ExeName = "kiku-worker.exe";
    public const string ModelDirectoryName = "whisper-cpp";

    private static readonly string[] Sizes =
        ["large-v3-turbo", "large-v3", "large-v2", "large", "medium", "small", "base", "tiny"];

    // Same preference order as the Rust side: q8_0 is the closest match to faster-whisper int8.
    private static readonly string[] Suffixes = ["-q8_0", "-q5_1", "-q5_0", ""];

    /// <summary>
    /// The worker exe next to the app (<c>&lt;baseDir&gt;/tools/kiku-worker</c>), or walking up to a
    /// dev checkout's <c>tools/kiku-worker</c>. Null when not built/bundled.
    /// </summary>
    public static string? LocateExecutable(string? baseDirectory = null)
        => WalkUp(baseDirectory, Path.Combine("tools", "kiku-worker", ExeName), File.Exists);

    /// <summary>The GGML model directory (<c>models/whisper-cpp</c>) next to the app or in a dev checkout.</summary>
    public static string? LocateModelDirectory(string? baseDirectory = null)
        => WalkUp(baseDirectory, Path.Combine("models", ModelDirectoryName), Directory.Exists);

    /// <summary>
    /// Where models live (and are downloaded to): an existing <c>models/whisper-cpp</c> found by
    /// <see cref="LocateModelDirectory"/>, otherwise <c>&lt;baseDir&gt;/models/whisper-cpp</c>.
    /// </summary>
    public static string DefaultModelDirectory(string? baseDirectory = null)
        => LocateModelDirectory(baseDirectory)
           ?? Path.Combine(string.IsNullOrWhiteSpace(baseDirectory) ? AppContext.BaseDirectory : baseDirectory,
               "models", ModelDirectoryName);

    /// <summary>
    /// Resolves a model identifier (<c>small</c>, <c>Systran/faster-whisper-small</c> or a managed
    /// faster-whisper directory path) to a GGML file in <paramref name="modelDirectory"/>.
    /// </summary>
    public static string? ResolveModel(string? modelDirectory, string? model)
    {
        if (string.IsNullOrWhiteSpace(model))
        {
            return null;
        }

        if (File.Exists(model))
        {
            return model;
        }

        if (string.IsNullOrWhiteSpace(modelDirectory) || !Directory.Exists(modelDirectory))
        {
            return null;
        }

        var size = CanonicalSize(model);
        foreach (var suffix in Suffixes)
        {
            var candidate = Path.Combine(modelDirectory, $"ggml-{size}{suffix}.bin");
            if (File.Exists(candidate))
            {
                return candidate;
            }
        }

        return null;
    }

    /// <summary>Maps any model identifier to a whisper.cpp size name (e.g. <c>small</c>).</summary>
    public static string CanonicalSize(string model)
    {
        var trimmed = model.TrimEnd('\\', '/');
        var name = Path.GetFileName(trimmed);
        var baseName = (string.IsNullOrEmpty(name) ? trimmed : name).ToLowerInvariant();
        foreach (var size in Sizes)
        {
            if (baseName.Contains(size, StringComparison.Ordinal))
            {
                return size;
            }
        }

        return baseName;
    }

    private static string? WalkUp(string? baseDirectory, string relative, Func<string, bool> exists)
    {
        var dir = new DirectoryInfo(string.IsNullOrWhiteSpace(baseDirectory) ? AppContext.BaseDirectory : baseDirectory);
        for (var i = 0; dir is not null && i < 8; i++, dir = dir.Parent)
        {
            var candidate = Path.Combine(dir.FullName, relative);
            if (exists(candidate))
            {
                return candidate;
            }
        }

        return null;
    }
}
