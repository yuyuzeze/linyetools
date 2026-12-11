namespace KikuCaption.Speech.Worker;

/// <summary>Locations and timeouts for launching the speech worker process (Rust or Python).</summary>
public sealed class WhisperWorkerOptions
{
    /// <summary>Path to the venv Python executable.</summary>
    public required string PythonExecutable { get; init; }

    /// <summary>Path to <c>main.py</c>.</summary>
    public required string WorkerScript { get; init; }

    /// <summary>Explicit, discoverable model cache directory (passed as --download-root).</summary>
    public string? ModelCacheDirectory { get; init; }

    /// <summary>How long to wait for a graceful exit before killing the process tree.</summary>
    public TimeSpan ShutdownTimeout { get; init; } = TimeSpan.FromSeconds(5);

    /// <summary>Bounded capacity of the incoming message channel (back-pressure).</summary>
    public int IncomingCapacity { get; init; } = 256;

    /// <summary>
    /// Optional Rust worker (<c>kiku-worker.exe</c>). When it exists and a GGML model for the
    /// requested size is present in <see cref="NativeModelDirectory"/>, it is launched instead of
    /// Python. Same protocol, no Python install needed.
    /// </summary>
    public string? NativeExecutable { get; init; }

    /// <summary>Directory holding whisper.cpp GGML models (<c>ggml-small-q8_0.bin</c>, …).</summary>
    public string? NativeModelDirectory { get; init; }

    /// <summary>True when the Rust worker exe is present.</summary>
    public bool HasNativeExecutable =>
        !string.IsNullOrWhiteSpace(NativeExecutable) && File.Exists(NativeExecutable);

    /// <summary>
    /// True when <paramref name="model"/> can run on the Rust worker. A null model (caller does not
    /// know it yet) only requires the exe; the worker reports a missing model at initialize.
    /// </summary>
    public bool CanUseNative(string? model) =>
        HasNativeExecutable
        && (model is null || NativeWhisperWorker.ResolveModel(NativeModelDirectory, model) is not null);
}
