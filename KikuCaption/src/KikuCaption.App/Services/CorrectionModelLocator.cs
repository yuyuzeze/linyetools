using KikuCaption.Speech.Worker;

namespace KikuCaption.App.Services;

/// <summary>Finds the local whisper.cpp medium model used for post-meeting correction (no network).</summary>
public sealed class CorrectionModelLocator
{
    private readonly WhisperWorkerOptions _worker;

    public CorrectionModelLocator(WhisperWorkerOptions worker) => _worker = worker;

    public CorrectionModelAvailability Check()
    {
        var path = _worker.ResolveModel(ModelCatalog.Medium.Size);
        return new CorrectionModelAvailability(path is not null, path, _worker.ModelDirectory);
    }
}

/// <summary><see cref="ModelPath"/> is the GGML file; <see cref="CacheRoot"/> is the model directory.</summary>
public sealed record CorrectionModelAvailability(bool IsAvailable, string? ModelPath, string? CacheRoot);
