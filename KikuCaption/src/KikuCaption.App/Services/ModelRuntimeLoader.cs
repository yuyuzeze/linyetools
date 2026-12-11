using System.Diagnostics;
using System.IO;
using KikuCaption.Speech.Worker;
using Microsoft.Extensions.Logging;

namespace KikuCaption.App.Services;

/// <summary>Outcome of attempting a real whisper.cpp load of a GGML model file.</summary>
public enum ModelRuntimeLoadResult
{
    /// <summary>kiku-worker.exe is not available, so the file can only be size/hash checked.</summary>
    RuntimeUnavailable,

    /// <summary>whisper.cpp loaded the model successfully → RuntimeVerified.</summary>
    Loaded,

    /// <summary>A load was attempted and failed → Failed.</summary>
    Failed
}

/// <summary>Runs a real, short model-load check (R7B.1).</summary>
public interface IModelRuntimeLoader
{
    Task<ModelRuntimeLoadResult> TryLoadAsync(string modelPath, CancellationToken cancellationToken);
}

/// <summary>
/// Runs <c>kiku-worker.exe --check-model &lt;file&gt;</c>: whisper.cpp loads the model (no audio) and
/// exits 0 on success. Bounded by a timeout with kill-on-timeout so nothing lingers. Only the exit
/// code is used; no output is logged.
/// </summary>
public sealed class NativeModelRuntimeLoader : IModelRuntimeLoader
{
    private readonly WhisperWorkerOptions _worker;
    private readonly ILogger<NativeModelRuntimeLoader> _logger;
    private readonly TimeSpan _timeout;

    public NativeModelRuntimeLoader(WhisperWorkerOptions worker, ILogger<NativeModelRuntimeLoader> logger, TimeSpan? timeout = null)
    {
        _worker = worker;
        _logger = logger;
        _timeout = timeout ?? TimeSpan.FromMinutes(2);
    }

    public async Task<ModelRuntimeLoadResult> TryLoadAsync(string modelPath, CancellationToken cancellationToken)
    {
        if (!_worker.HasExecutable)
        {
            return ModelRuntimeLoadResult.RuntimeUnavailable;
        }

        var psi = new ProcessStartInfo
        {
            FileName = _worker.WorkerExecutable!,
            WorkingDirectory = Path.GetDirectoryName(_worker.WorkerExecutable!) ?? Environment.CurrentDirectory,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
            CreateNoWindow = true
        };
        psi.ArgumentList.Add("--check-model");
        psi.ArgumentList.Add(modelPath);

        using var process = new Process { StartInfo = psi };
        using var timeoutCts = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        timeoutCts.CancelAfter(_timeout);

        process.Start();
        // Drain the pipes so a chatty child can never block on a full buffer.
        var drainOut = process.StandardOutput.ReadToEndAsync(CancellationToken.None);
        var drainErr = process.StandardError.ReadToEndAsync(CancellationToken.None);
        try
        {
            await process.WaitForExitAsync(timeoutCts.Token).ConfigureAwait(false);
            await Task.WhenAll(drainOut, drainErr).ConfigureAwait(false);
            _logger.LogInformation("Runtime model check exit code: {Code}.", process.ExitCode);
            return process.ExitCode == 0 ? ModelRuntimeLoadResult.Loaded : ModelRuntimeLoadResult.Failed;
        }
        catch (OperationCanceledException)
        {
            try { process.Kill(entireProcessTree: true); } catch { /* best effort */ }
            if (cancellationToken.IsCancellationRequested)
            {
                throw;
            }

            _logger.LogWarning("Runtime model check timed out and was killed.");
            return ModelRuntimeLoadResult.Failed;
        }
    }
}
