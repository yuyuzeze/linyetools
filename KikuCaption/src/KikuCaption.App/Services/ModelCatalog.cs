using System.IO;

namespace KikuCaption.App.Services;

/// <summary>
/// One downloadable whisper.cpp GGML model (R7B). The file name, SHA-256 and size are pinned here, so
/// a download is accepted only if it is byte-for-byte the expected file. <see cref="ComponentId"/>
/// is also the id used by the model-usage registry.
/// </summary>
public sealed record ModelCatalogEntry(
    string ComponentId,
    string Size,
    string FileName,
    string Sha256,
    long SizeBytes,
    ModelRole Role,
    string NameKey);

public enum ModelRole
{
    /// <summary>Real-time recognition model (small).</summary>
    Realtime,

    /// <summary>Post-meeting corrected-caption model (medium).</summary>
    Correction
}

/// <summary>The fixed set of models KikuMemo knows how to download (R7B).</summary>
public sealed class ModelCatalog
{
    /// <summary>The GGML model directory (models/whisper-cpp), or null when unknown.</summary>
    public string? ModelDirectory { get; }

    public ModelCatalog(string? modelDirectory) => ModelDirectory = modelDirectory;

    // Pinned from huggingface.co/ggerganov/whisper.cpp (LFS sha256 + size).
    public static readonly ModelCatalogEntry Small = new(
        "whisper-small", "small", "ggml-small-q8_0.bin",
        "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f", 264_464_607L,
        ModelRole.Realtime, "Models.Small");

    public static readonly ModelCatalogEntry Medium = new(
        "whisper-medium", "medium", "ggml-medium-q8_0.bin",
        "42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502", 823_369_779L,
        ModelRole.Correction, "Models.Medium");

    public IReadOnlyList<ModelCatalogEntry> Entries { get; } = new[] { Small, Medium };

    /// <summary>Maps a model name / id / path ("small", "whisper-medium", …) to a catalog entry.</summary>
    public static ModelCatalogEntry? Find(string? model)
    {
        if (string.IsNullOrWhiteSpace(model)) return null;
        var size = KikuCaption.Speech.Worker.NativeWhisperWorker.CanonicalSize(model.Replace("whisper-", string.Empty));
        return size switch
        {
            "small" => Small,
            "medium" => Medium,
            _ => null
        };
    }

    /// <summary>Where <paramref name="entry"/> is downloaded to, or null when the directory is unknown.</summary>
    public string? DownloadPath(ModelCatalogEntry entry)
        => string.IsNullOrWhiteSpace(ModelDirectory) ? null : Path.Combine(ModelDirectory, entry.FileName);

    /// <summary>
    /// The installed GGML file for <paramref name="entry"/> (any quantization the worker accepts,
    /// q8_0 first), or null when none is present.
    /// </summary>
    public string? InstalledPath(ModelCatalogEntry entry)
        => KikuCaption.Speech.Worker.NativeWhisperWorker.ResolveModel(ModelDirectory, entry.Size);
}
