using KikuCaption.Core.Interfaces;
using KikuCaption.Core.Models;
using Microsoft.Extensions.Logging;

namespace KikuCaption.App.Services;

/// <summary>
/// The single <see cref="IWhisperModelLocator"/> used by realtime, WAV, prewarm AND correction
/// (R7B.1). When a GGML file for the model is installed it returns that ABSOLUTE file path, which is
/// sent to the worker so it loads exactly the file the status page shows. Otherwise the model name
/// is passed through and the worker reports <c>model_not_found</c>. Logs only the model id + level.
/// </summary>
public sealed class WhisperModelLocator : IWhisperModelLocator
{
    private readonly ModelCatalog _catalog;
    private readonly ILogger<WhisperModelLocator> _logger;

    public WhisperModelLocator(ModelCatalog catalog, ILogger<WhisperModelLocator> logger)
    {
        _catalog = catalog;
        _logger = logger;
    }

    public WhisperModelResolution Resolve(string modelName, WhisperModelPurpose purpose)
    {
        var entry = ModelCatalog.Find(modelName);
        var path = entry is null
            ? KikuCaption.Speech.Worker.NativeWhisperWorker.ResolveModel(_catalog.ModelDirectory, modelName)
            : _catalog.InstalledPath(entry);
        var id = entry?.ComponentId ?? modelName;

        if (path is null)
        {
            _logger.LogInformation("Model {Id} ({Purpose}) is not installed.", id, purpose);
            return new WhisperModelResolution(id, modelName, entry is null ? string.Empty : _catalog.DownloadPath(entry) ?? string.Empty,
                false, ModelVerificationLevel.None, false);
        }

        var level = entry is not null && string.Equals(System.IO.Path.GetFileName(path), entry.FileName, StringComparison.OrdinalIgnoreCase)
            ? ModelVerificationLevel.RuntimeVerified
            : ModelVerificationLevel.StructureVerified;
        _logger.LogInformation("Model {Id} ({Purpose}) resolved to an installed GGML file ({Level}).", id, purpose, level);
        return new WhisperModelResolution(id, path, path, true, level, true);
    }
}
