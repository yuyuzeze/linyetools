using KikuCaption.Core.Interfaces;
using KikuCaption.Speech.Worker;
using Microsoft.Extensions.Logging.Abstractions;

namespace KikuCaption.Speech.Tests;

/// <summary>Shared helpers for gated real-model tests (KIKU_REALMODEL=1).</summary>
internal static class RealModelSupport
{
    public static bool Enabled => Environment.GetEnvironmentVariable("KIKU_REALMODEL") == "1";

    public static string? ChineseWav => Environment.GetEnvironmentVariable("KIKU_ZH_WAV");

    public static (WhisperWorkerOptions Options, string ModelDir)? Locate()
    {
        // Rust worker (tools/kiku-worker) + GGML small model (models/whisper-cpp) from the dev tree.
        var exe = NativeWhisperWorker.LocateExecutable(AppContext.BaseDirectory);
        var modelDir = NativeWhisperWorker.LocateModelDirectory(AppContext.BaseDirectory);
        if (exe is null || modelDir is null || NativeWhisperWorker.ResolveModel(modelDir, "small") is null)
        {
            return null;
        }

        return (new WhisperWorkerOptions { WorkerExecutable = exe, ModelDirectory = modelDir }, modelDir);
    }

    public static Func<ISpeechRecognizer> RecognizerFactory(WhisperWorkerOptions options)
        => () => new WhisperSpeechRecognizer(
            new ProcessWhisperWorker(options, NullLogger<ProcessWhisperWorker>.Instance),
            NullLogger<WhisperSpeechRecognizer>.Instance);
}
