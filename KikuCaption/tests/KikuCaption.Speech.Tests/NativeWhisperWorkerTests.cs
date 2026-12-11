using System.Runtime.CompilerServices;
using KikuCaption.Core.Enums;
using KikuCaption.Core.Exceptions;
using KikuCaption.Core.Models;
using KikuCaption.Speech.Worker;
using Microsoft.Extensions.Logging.Abstractions;
using Xunit;
using Xunit.Abstractions;

namespace KikuCaption.Speech.Tests;

/// <summary>
/// Rust worker (<c>kiku-worker.exe</c>) selection and model resolution. The real-process tests are
/// gated by <c>KIKU_REALMODEL=1</c> (like the Python worker tests) and need
/// <c>scripts/build-kiku-worker.sh</c> output plus a GGML model in <c>models/whisper-cpp</c>.
/// Set <c>KIKU_JA_PCM</c> to a raw 16 kHz mono s16le Japanese clip to also check recognised text.
/// </summary>
public sealed class NativeWhisperWorkerTests : IDisposable
{
    private readonly ITestOutputHelper _output;
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "kiku-native-" + Guid.NewGuid().ToString("N"));

    public NativeWhisperWorkerTests(ITestOutputHelper output)
    {
        _output = output;
        Directory.CreateDirectory(_dir);
    }

    public void Dispose()
    {
        try { Directory.Delete(_dir, recursive: true); } catch { /* best effort */ }
    }

    private string Touch(string name)
    {
        var path = Path.Combine(_dir, name);
        File.WriteAllBytes(path, [0]);
        return path;
    }

    [Theory]
    [InlineData("small", "small")]
    [InlineData("Systran/faster-whisper-medium", "medium")]
    [InlineData(@"C:\models\whisper\models--Systran--faster-whisper-small\", "small")]
    [InlineData(@"D:\m\faster-whisper-large-v3-turbo", "large-v3-turbo")]
    [InlineData("custom", "custom")]
    public void CanonicalSize_MatchesRustSide(string model, string expected)
        => Assert.Equal(expected, NativeWhisperWorker.CanonicalSize(model));

    [Fact]
    public void ResolveModel_PrefersQ8_ThenPlain_AndAcceptsFilePaths()
    {
        Assert.Null(NativeWhisperWorker.ResolveModel(_dir, "small"));

        var plain = Touch("ggml-small.bin");
        Assert.Equal(plain, NativeWhisperWorker.ResolveModel(_dir, "small"));

        var q8 = Touch("ggml-small-q8_0.bin");
        Assert.Equal(q8, NativeWhisperWorker.ResolveModel(_dir, "small"));
        Assert.Equal(q8, NativeWhisperWorker.ResolveModel(_dir, @"X:\cache\faster-whisper-small"));
        Assert.Equal(plain, NativeWhisperWorker.ResolveModel(null, plain));

        Assert.Null(NativeWhisperWorker.ResolveModel(_dir, "medium"));
        Assert.Null(NativeWhisperWorker.ResolveModel(_dir, null));
        Assert.Null(NativeWhisperWorker.ResolveModel(Path.Combine(_dir, "missing"), "small"));
    }

    [Fact]
    public void CanUseNative_NeedsExe_AndAModelForTheRequestedSize()
    {
        Touch("ggml-small-q8_0.bin");
        var noExe = Options(nativeExe: Path.Combine(_dir, "kiku-worker.exe"));
        Assert.False(noExe.CanUseNative("small"));

        var withExe = Options(nativeExe: Touch("kiku-worker.exe"));
        Assert.True(withExe.CanUseNative("small"));
        Assert.True(withExe.CanUseNative(null)); // model not known yet: the exe alone is enough
        Assert.False(withExe.CanUseNative("medium")); // e.g. correction before ggml-medium exists
    }

    [Fact]
    public async Task StartAsync_FallsBackToPython_WhenRustWorkerLacksTheModel()
    {
        // The Rust exe "exists" but has no medium model, so the Python path must be taken; its
        // python.exe is missing here, which proves the fallback without launching anything.
        var options = Options(nativeExe: Touch("kiku-worker.exe"));
        await using var worker = new ProcessWhisperWorker(options, NullLogger<ProcessWhisperWorker>.Instance);

        var ex = await Assert.ThrowsAsync<SpeechRecognitionException>(() => worker.StartAsync("medium", CancellationToken.None));
        Assert.Equal("python_missing", ex.Code);
        Assert.False(worker.IsNative);
    }

    private WhisperWorkerOptions Options(string nativeExe) => new()
    {
        PythonExecutable = Path.Combine(_dir, "no-python.exe"),
        WorkerScript = Path.Combine(_dir, "main.py"),
        NativeExecutable = nativeExe,
        NativeModelDirectory = _dir
    };

    // --- real process (gated) ------------------------------------------------------------------

    private static bool Enabled => Environment.GetEnvironmentVariable("KIKU_REALMODEL") == "1";

    private static WhisperWorkerOptions? LocateReal()
    {
        var exe = NativeWhisperWorker.LocateExecutable(AppContext.BaseDirectory);
        var models = NativeWhisperWorker.LocateModelDirectory(AppContext.BaseDirectory);
        if (exe is null || NativeWhisperWorker.ResolveModel(models, "small") is null)
        {
            return null;
        }

        return new WhisperWorkerOptions
        {
            PythonExecutable = "python-not-needed",
            WorkerScript = string.Empty,
            NativeExecutable = exe,
            NativeModelDirectory = models
        };
    }

    [Fact]
    public async Task RealRustWorker_RoundTrips_AndExitsCleanly()
    {
        if (!Enabled || LocateReal() is not { } options)
        {
            _output.WriteLine("[SKIPPED] 需要 KIKU_REALMODEL=1、tools/kiku-worker 和 models/whisper-cpp/ggml-small*.bin。");
            return;
        }

        var worker = new ProcessWhisperWorker(options, NullLogger<ProcessWhisperWorker>.Instance);
        var recognizer = new PythonSpeechRecognizer(worker, NullLogger<PythonSpeechRecognizer>.Instance);
        await recognizer.InitializeAsync(new SpeechOptions
        {
            Language = "ja",
            Model = "small",
            BeamSize = 2,
            InitialPrompt = "技術会議の字幕。",
            Hotwords = ["施策", "DMO"],
            InitializeTimeout = TimeSpan.FromMinutes(1)
        }, CancellationToken.None);
        Assert.True(worker.IsNative);

        var pcmPath = Environment.GetEnvironmentVariable("KIKU_JA_PCM");
        var audio = !string.IsNullOrWhiteSpace(pcmPath) && File.Exists(pcmPath)
            ? Pcm(File.ReadAllBytes(pcmPath), maxSeconds: 10)
            : Silence(3);

        var text = new List<string>();
        await foreach (var update in recognizer.RecognizeAsync(audio, CancellationToken.None))
        {
            Assert.True(update.EndTime >= update.StartTime);
            if (update.Kind == TranscriptUpdateKind.FinalCandidate)
            {
                text.Add(update.Text);
            }
        }

        _output.WriteLine($"finals={text.Count} text={string.Concat(text)}");
        if (!string.IsNullOrWhiteSpace(pcmPath))
        {
            Assert.Contains(string.Concat(text), c => c is >= '\u3040' and <= '\u30FF' or >= '\u4E00' and <= '\u9FFF');
        }

        await recognizer.DisposeAsync();
        Assert.True(worker.HasExited, "Rust worker should exit after dispose (no orphan).");
    }

    private static async IAsyncEnumerable<AudioChunk> Pcm(byte[] pcm, double maxSeconds,
        [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        const int bytesPerSecond = 32000, chunk = 16000;
        int limit = Math.Min(pcm.Length, (int)(maxSeconds * bytesPerSecond)) & ~1;
        for (int offset = 0; offset < limit; offset += chunk)
        {
            cancellationToken.ThrowIfCancellationRequested();
            int n = Math.Min(chunk, limit - offset);
            yield return new AudioChunk(pcm.AsMemory(offset, n),
                TimeSpan.FromSeconds((double)offset / bytesPerSecond), TimeSpan.FromSeconds((double)n / bytesPerSecond));
            await Task.Yield();
        }
    }

    private static IAsyncEnumerable<AudioChunk> Silence(double seconds)
        => Pcm(new byte[(int)(seconds * 32000)], seconds);
}
