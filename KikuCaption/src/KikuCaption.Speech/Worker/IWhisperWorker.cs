using KikuCaption.Speech.Protocol;

namespace KikuCaption.Speech.Worker;

/// <summary>
/// Abstraction over the resident worker process transport. Lets the recognizer be unit tested
/// with a fake worker (no Python, no model). Exactly one consumer reads
/// <see cref="ReadMessagesAsync"/>; <see cref="SendAsync"/> is safe to call concurrently
/// (writes are serialized).
/// </summary>
public interface IWhisperWorker : IAsyncDisposable
{
    Task StartAsync(CancellationToken cancellationToken);

    /// <summary>
    /// Starts the worker for <paramref name="model"/>. A transport may pick a backend that can serve
    /// that model (the Rust worker when its GGML model is present, otherwise Python).
    /// </summary>
    Task StartAsync(string? model, CancellationToken cancellationToken) => StartAsync(cancellationToken);

    Task SendAsync(ProtocolMessage message, CancellationToken cancellationToken);

    IAsyncEnumerable<ProtocolMessage> ReadMessagesAsync(CancellationToken cancellationToken);

    bool HasExited { get; }

    int? ExitCode { get; }

    /// <summary>Returns a snapshot of recent worker stderr diagnostics (never contains PCM).</summary>
    string DrainStandardError();
}
