namespace KikuCaption.Speech.Worker;

/// <summary>Location and timeouts for launching the Rust speech worker (<c>kiku-worker.exe</c>).</summary>
public sealed class WhisperWorkerOptions
{
    /// <summary>Path to <c>kiku-worker.exe</c> (built by <c>scripts/build-kiku-worker.sh</c>).</summary>
    public string? WorkerExecutable { get; init; }

    /// <summary>Directory holding the whisper.cpp GGML models (<c>ggml-small-q8_0.bin</c>, …).</summary>
    public string? ModelDirectory { get; init; }

    /// <summary>How long to wait for a graceful exit before killing the process tree.</summary>
    public TimeSpan ShutdownTimeout { get; init; } = TimeSpan.FromSeconds(5);

    /// <summary>Bounded capacity of the incoming message channel (back-pressure).</summary>
    public int IncomingCapacity { get; init; } = 256;

    /// <summary>True when the worker exe is present.</summary>
    public bool HasExecutable =>
        !string.IsNullOrWhiteSpace(WorkerExecutable) && File.Exists(WorkerExecutable);

    /// <summary>The GGML file that would serve <paramref name="model"/>, or null when not installed.</summary>
    public string? ResolveModel(string? model) => NativeWhisperWorker.ResolveModel(ModelDirectory, model);

    /// <summary>True when the worker exe exists and a GGML model for <paramref name="model"/> is installed.</summary>
    public bool CanServe(string model) => HasExecutable && ResolveModel(model) is not null;
}
