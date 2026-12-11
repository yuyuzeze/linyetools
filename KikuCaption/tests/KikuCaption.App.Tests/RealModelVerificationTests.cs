using System.Diagnostics;
using System.IO;
using KikuCaption.App.Services;
using KikuCaption.Core.Models;
using KikuCaption.Speech.Worker;
using Microsoft.Extensions.Logging.Abstractions;
using Xunit;
using Xunit.Abstractions;

namespace KikuCaption.App.Tests;

/// <summary>
/// R7B.2 REAL model verification: runs the actual <see cref="NativeModelRuntimeLoader"/>
/// (<c>kiku-worker --check-model</c>) against the dev tree's GGML model. Opt-in via
/// KIKU_REAL_MODEL_TESTS=1 (self-skips otherwise so the normal suite stays fast and portable). They
/// never fabricate success: with no worker/model they report "not found" and assert nothing.
/// </summary>
public sealed class RealModelVerificationTests
{
    private readonly ITestOutputHelper _out;
    public RealModelVerificationTests(ITestOutputHelper output) => _out = output;

    private static bool Enabled => Environment.GetEnvironmentVariable("KIKU_REAL_MODEL_TESTS") == "1";

    private static WhisperWorkerOptions? Worker()
    {
        var exe = NativeWhisperWorker.LocateExecutable(AppContext.BaseDirectory);
        return exe is null
            ? null
            : new WhisperWorkerOptions { WorkerExecutable = exe, ModelDirectory = NativeWhisperWorker.LocateModelDirectory(AppContext.BaseDirectory) };
    }

    [Fact]
    public async Task Real_Small_RuntimeLoads_AndLocatorHandsTheSameFileToTheWorker()
    {
        if (!Enabled) { _out.WriteLine("skipped: KIKU_REAL_MODEL_TESTS != 1"); return; }

        var worker = Worker();
        var model = worker?.ResolveModel("small");
        if (worker is null || model is null)
        {
            _out.WriteLine($"not found: worker={worker is not null}, model={model is not null}; nothing asserted.");
            return; // no fake success
        }

        var resolution = new WhisperModelLocator(new ModelCatalog(worker.ModelDirectory), NullLogger<WhisperModelLocator>.Instance)
            .Resolve("small", WhisperModelPurpose.Realtime);
        Assert.True(resolution.IsManagedInstall);
        Assert.Equal(model, resolution.ModelName);

        var loader = new NativeModelRuntimeLoader(worker, NullLogger<NativeModelRuntimeLoader>.Instance);
        var sw = Stopwatch.StartNew();
        var result = await loader.TryLoadAsync(resolution.ModelName, CancellationToken.None);
        _out.WriteLine($"real load result={result} elapsed_ms={sw.ElapsedMilliseconds}");
        Assert.Equal(ModelRuntimeLoadResult.Loaded, result);
    }

    [Fact]
    public async Task Real_CorruptFile_FailsToLoad()
    {
        if (!Enabled) { _out.WriteLine("skipped: KIKU_REAL_MODEL_TESTS != 1"); return; }

        var worker = Worker();
        if (worker is null) { _out.WriteLine("not found: kiku-worker; nothing asserted."); return; }

        var bogus = Path.Combine(Path.GetTempPath(), "kiku_bogus_" + Guid.NewGuid().ToString("N") + ".bin");
        await File.WriteAllBytesAsync(bogus, new byte[4096]);
        try
        {
            var result = await new NativeModelRuntimeLoader(worker, NullLogger<NativeModelRuntimeLoader>.Instance)
                .TryLoadAsync(bogus, CancellationToken.None);
            Assert.Equal(ModelRuntimeLoadResult.Failed, result);
        }
        finally
        {
            File.Delete(bogus);
        }
    }

    [Fact] // no exe → the loader reports RuntimeUnavailable without launching anything (always runs)
    public async Task MissingWorker_IsRuntimeUnavailable()
    {
        var loader = new NativeModelRuntimeLoader(
            new WhisperWorkerOptions { WorkerExecutable = Path.Combine(Path.GetTempPath(), Guid.NewGuid().ToString("N"), "kiku-worker.exe") },
            NullLogger<NativeModelRuntimeLoader>.Instance);
        Assert.Equal(ModelRuntimeLoadResult.RuntimeUnavailable, await loader.TryLoadAsync("x.bin", CancellationToken.None));
    }
}
