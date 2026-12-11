using System.IO;
using System.Net.Http;
using KikuCaption.ComponentManagement.Downloading;
using KikuCaption.ComponentManagement.Installing;
using KikuCaption.ComponentManagement.Progress;
using KikuCaption.Core.Interfaces;
using KikuCaption.Core.Models;
using Microsoft.Extensions.Logging;

namespace KikuCaption.App.Services;

/// <summary>Presence + verification of an installed model.</summary>
public sealed record ModelInstallStatus(
    bool Installed, long SizeBytes, string? Path, ModelVerificationLevel VerificationLevel, string? Version);

/// <summary>Where GGML models are downloaded from (appsettings <c>ModelDownload</c> section).</summary>
public sealed class ModelDownloadOptions
{
    /// <summary>False disables every model download (no network request is made).</summary>
    public bool Enabled { get; init; } = true;

    /// <summary>
    /// HTTPS base URL that serves <c>ggml-*.bin</c> by file name. Defaults to the official
    /// whisper.cpp repository; point it at an internal mirror if Hugging Face is blocked. Whatever
    /// the source, the pinned SHA-256 + size must match or the file is rejected.
    /// </summary>
    public string BaseUrl { get; init; } = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/";

    /// <summary>Per-request timeout is governed by the HTTP client; this caps redirects per download.</summary>
    public int MaxRedirects { get; init; } = 5;
}

/// <summary>Coordinates model status + one-click download for the environment page (R7B).</summary>
public interface IModelDownloadCoordinator
{
    /// <summary>True when downloads are enabled and a valid HTTPS source is configured.</summary>
    bool RemoteConfigured { get; }

    /// <summary>Presence + size check of the GGML file. No network.</summary>
    ModelInstallStatus GetStatus(ModelCatalogEntry entry);

    /// <summary>
    /// Downloads the entry's GGML file (HTTPS, controlled redirects, pinned size + SHA-256, atomic
    /// rename) into the model directory, then has whisper.cpp load it. Throws
    /// <see cref="ComponentInstallException"/> with a stable code on any failure.
    /// </summary>
    Task InstallAsync(ModelCatalogEntry entry, IProgress<ComponentInstallProgress>? progress, CancellationToken cancellationToken);
}

/// <summary>
/// Default <see cref="IModelDownloadCoordinator"/>. Never logs URLs/credentials/captions; only model
/// ids and outcomes.
/// </summary>
public sealed class ModelDownloadCoordinator : IModelDownloadCoordinator
{
    private readonly ModelCatalog _catalog;
    private readonly SecureDownloader _downloader;
    private readonly IModelRuntimeLoader _runtime;
    private readonly IModelUsageRegistry _usage;
    private readonly ModelDownloadOptions _options;
    private readonly ILogger<ModelDownloadCoordinator> _logger;
    private readonly long _minModelBytes;

    public ModelDownloadCoordinator(
        ModelCatalog catalog,
        SecureDownloader downloader,
        IModelRuntimeLoader runtime,
        IModelUsageRegistry usage,
        ModelDownloadOptions options,
        ILogger<ModelDownloadCoordinator> logger,
        long minModelBytes = 10_000_000L)
    {
        _catalog = catalog;
        _downloader = downloader;
        _runtime = runtime;
        _usage = usage;
        _options = options;
        _logger = logger;
        _minModelBytes = minModelBytes;
    }

    public bool RemoteConfigured =>
        _options.Enabled
        && KikuCaption.ComponentManagement.Security.ResourceSecurity.IsAllowedUrl(_options.BaseUrl, allowInsecureHttp: false);

    public ModelInstallStatus GetStatus(ModelCatalogEntry entry)
    {
        var path = _catalog.InstalledPath(entry);
        if (path is null)
        {
            return new ModelInstallStatus(false, 0, _catalog.DownloadPath(entry), ModelVerificationLevel.None, null);
        }

        try
        {
            long size = new FileInfo(path).Length;
            if (size < _minModelBytes)
            {
                return new ModelInstallStatus(false, size, path, ModelVerificationLevel.None, null);
            }

            // The pinned file is only ever produced by a SHA-256-verified download that whisper.cpp then
            // loaded; any other GGML file (manually placed, other quantization) is reported as present
            // but not runtime-verified.
            bool pinned = string.Equals(Path.GetFileName(path), entry.FileName, StringComparison.OrdinalIgnoreCase)
                          && size == entry.SizeBytes;
            return new ModelInstallStatus(true, size, path,
                pinned ? ModelVerificationLevel.RuntimeVerified : ModelVerificationLevel.StructureVerified,
                Path.GetFileNameWithoutExtension(path));
        }
        catch
        {
            return new ModelInstallStatus(false, 0, path, ModelVerificationLevel.None, null);
        }
    }

    public async Task InstallAsync(ModelCatalogEntry entry, IProgress<ComponentInstallProgress>? progress, CancellationToken cancellationToken)
    {
        if (!RemoteConfigured)
        {
            throw new ComponentInstallException("no-source", "Model download is disabled or has no HTTPS source.");
        }

        var destination = _catalog.DownloadPath(entry)
            ?? throw new ComponentInstallException("no-model-dir", "The model directory is unknown.");

        if (_usage.IsInUse(entry.ComponentId))
        {
            throw new ComponentInstallException("in-use", "The model is in use; stop recognition first.");
        }

        var url = _options.BaseUrl.TrimEnd('/') + "/" + entry.FileName;
        _logger.LogInformation("Downloading model {Id}.", entry.ComponentId);
        progress?.Report(new ComponentInstallProgress(ComponentInstallPhases.Downloading, 0, entry.SizeBytes));

        var phaseMapped = progress is null
            ? null
            : new SyncProgress(p => progress.Report(p with { PhaseKey = ComponentInstallPhases.Downloading }));
        try
        {
            await _downloader.DownloadAsync(url, entry.Sha256, entry.SizeBytes, destination, maxBytes: entry.SizeBytes,
                allowInsecureHttp: false, phaseMapped, cancellationToken).ConfigureAwait(false);
        }
        catch (DownloadValidationException ex)
        {
            throw new ComponentInstallException(ex.Code, "The downloaded model failed validation.", ex);
        }
        catch (HttpRequestException ex)
        {
            throw new ComponentInstallException("network", "The model could not be downloaded.", ex);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            throw new ComponentInstallException("io", "The model could not be written to disk.", ex);
        }

        progress?.Report(new ComponentInstallProgress(ComponentInstallPhases.Verifying, entry.SizeBytes, entry.SizeBytes));
        var load = await _runtime.TryLoadAsync(destination, cancellationToken).ConfigureAwait(false);
        if (load == ModelRuntimeLoadResult.Failed)
        {
            try { File.Delete(destination); } catch { /* best effort */ }
            throw new ComponentInstallException("runtime-load", "whisper.cpp could not load the downloaded model.");
        }

        _logger.LogInformation("Model {Id} installed ({Load}).", entry.ComponentId, load);
    }

    // Progress<T> posts to the captured context; the downloader already runs off the UI thread, so a
    // synchronous forwarder keeps ordering without an extra hop.
    private sealed class SyncProgress(Action<ComponentInstallProgress> report) : IProgress<ComponentInstallProgress>
    {
        public void Report(ComponentInstallProgress value) => report(value);
    }
}
