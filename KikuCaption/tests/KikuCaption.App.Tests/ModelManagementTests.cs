using System.IO;
using System.Net.Http;
using KikuCaption.App.Localization;
using KikuCaption.App.Services;
using KikuCaption.App.ViewModels;
using KikuCaption.ComponentManagement.Installing;
using KikuCaption.ComponentManagement.Progress;
using KikuCaption.Core.Interfaces;
using KikuCaption.Core.Models;
using Microsoft.Extensions.Logging.Abstractions;
using Xunit;

namespace KikuCaption.App.Tests;

public class ModelManagementTests
{
    private sealed class FakeCoordinator : IModelDownloadCoordinator
    {
        public bool RemoteConfigured { get; set; } = true;
        public ModelInstallStatus Status = new(false, 0, "dir", ModelVerificationLevel.None, null);
        public Func<Task>? OnInstall;
        public int InstallCalls;

        public ModelInstallStatus GetStatus(ModelCatalogEntry entry) => Status;

        public async Task InstallAsync(ModelCatalogEntry entry, IProgress<ComponentInstallProgress>? progress, CancellationToken ct)
        {
            InstallCalls++;
            progress?.Report(new ComponentInstallProgress(ComponentInstallPhases.Downloading, 0, 100));
            if (OnInstall is not null) await OnInstall();
        }
    }

    private static ModelDownloadViewModel MakeVm(FakeCoordinator coord, SessionModeState mode)
        => new(ModelCatalog.Small, coord, new LocalizationService(), mode,
            NullLogger<ModelDownloadViewModel>.Instance);

    // ---- VM: status / gating -------------------------------------------------------------------

    [Fact] // R7B.1: speech off → grey, non-blocking; but download is NOT gated by speech recognition
    public void SpeechOff_IsGrey_ButStillDownloadable()
    {
        var mode = new SessionModeState { SpeechRecognitionEnabled = false };
        var vm = MakeVm(new FakeCoordinator { RemoteConfigured = true }, mode);

        Assert.Equal("#616161", vm.StatusColor);                 // grey
        Assert.Equal(new LocalizationService()["Models.NotNeeded"], vm.StatusText);
        Assert.True(vm.CanDownload);                              // pre-install allowed even when off
    }

    [Fact] // R7B.1: no configured manifest → Download disabled + "no source" note
    public void NoManifest_DownloadDisabled_ShowsNote()
    {
        var vm = MakeVm(new FakeCoordinator { RemoteConfigured = false }, new SessionModeState());
        Assert.False(vm.CanDownload);
        Assert.True(vm.ShowNoSource);
        Assert.Equal(new LocalizationService()["Models.NoSource"], vm.NoSourceText);
    }

    [Fact] // R7B.1: installed + RuntimeVerified → green "Installed"
    public void RuntimeVerified_IsGreen()
    {
        var vm = MakeVm(new FakeCoordinator { Status = new(true, 5_000, "dir", ModelVerificationLevel.RuntimeVerified, "1") },
            new SessionModeState());
        Assert.Equal("#2E7D32", vm.StatusColor);
        Assert.Equal(new LocalizationService()["Models.Installed"], vm.StatusText);
        Assert.False(vm.CanDownload);
    }

    [Fact] // R7B.1: installed + StructureVerified → blue "downloaded, pending runtime verification"
    public void StructureVerified_IsPending_NotReady()
    {
        var vm = MakeVm(new FakeCoordinator { Status = new(true, 5_000, "dir", ModelVerificationLevel.StructureVerified, "1") },
            new SessionModeState());
        Assert.Equal("#1565C0", vm.StatusColor);
        Assert.Equal(new LocalizationService()["Models.DownloadedPendingRuntime"], vm.StatusText);
    }

    [Fact] // install success flips to installed; failure shows a code + retry
    public async Task Install_SuccessAndFailure()
    {
        var coord = new FakeCoordinator();
        coord.OnInstall = () => { coord.Status = new(true, 5_000, "dir", ModelVerificationLevel.RuntimeVerified, "1"); return Task.CompletedTask; };
        var vm = MakeVm(coord, new SessionModeState());
        int completed = 0;
        vm.InstallCompleted += (_, _) => completed++;
        await vm.DownloadCommand.ExecuteAsync(null);
        Assert.True(vm.Installed);
        Assert.Equal(1, completed); // drives the environment page re-check
        Assert.False(vm.HasError);

        var coord2 = new FakeCoordinator { OnInstall = () => throw new ComponentInstallException("sha256", "bad") };
        var vm2 = MakeVm(coord2, new SessionModeState());
        await vm2.DownloadCommand.ExecuteAsync(null);
        Assert.Contains("sha256", vm2.ErrorText);
        Assert.True(vm2.CanRetry);
    }

    // ---- reference-counted usage registry ------------------------------------------------------

    [Fact] // R7B.1: each entry point's lease keeps only that model in use
    public void Registry_Leases_TrackOnlyThatModel()
    {
        var registry = new ModelUsageRegistry();
        using (registry.Acquire("whisper-small", WhisperModelPurpose.Realtime))
        {
            Assert.True(registry.IsInUse("whisper-small"));
            Assert.False(registry.IsInUse("whisper-medium")); // independent
        }

        Assert.False(registry.IsInUse("whisper-small"));
    }

    [Fact] // R7B.1: two concurrent leases — free only after BOTH release
    public void Registry_RefCount_RequiresAllReleased()
    {
        var registry = new ModelUsageRegistry();
        var lease1 = registry.Acquire("whisper-small", WhisperModelPurpose.Realtime);
        var lease2 = registry.Acquire("whisper-small", WhisperModelPurpose.WavRecognition);

        Assert.True(registry.IsInUse("whisper-small"));
        lease1.Dispose();
        Assert.True(registry.IsInUse("whisper-small")); // still one holder
        lease2.Dispose();
        Assert.False(registry.IsInUse("whisper-small"));
    }

    [Fact] // R7B.1: double-dispose does not under-count (idempotent release)
    public void Registry_DoubleDispose_IsSafe()
    {
        var registry = new ModelUsageRegistry();
        var lease = registry.Acquire("whisper-small", WhisperModelPurpose.Realtime);
        lease.Dispose();
        lease.Dispose(); // no throw, no negative count
        Assert.False(registry.IsInUse("whisper-small"));
    }

    // ---- canonical model id --------------------------------------------------------------------

    [Theory] // R7B.2: ids/aliases/case all canonicalize to one stable id
    [InlineData("whisper-small", "whisper-small")]
    [InlineData("Whisper-Small", "whisper-small")]
    [InlineData("small", "whisper-small")]
    [InlineData("faster-whisper-small", "whisper-small")]
    [InlineData("whisper-medium", "whisper-medium")]
    [InlineData("MEDIUM", "whisper-medium")]
    public void CanonicalModelId_MapsAliasesAndCase(string input, string expected)
        => Assert.Equal(expected, CanonicalModelId.Resolve(input));

    [Fact] // R7B.2: catalog component ids ARE the canonical ids used by the leases
    public void Catalog_ComponentIds_AreCanonical()
    {
        Assert.Equal(CanonicalModelId.Small, ModelCatalog.Small.ComponentId);
        Assert.Equal(CanonicalModelId.Medium, ModelCatalog.Medium.ComponentId);
    }

    [Theory]
    [InlineData("small", "whisper-small")]
    [InlineData("whisper-medium", "whisper-medium")]
    [InlineData(@"C:\m\ggml-small-q8_0.bin", "whisper-small")]
    [InlineData("large-v3", null)]
    public void Catalog_Find_MapsNamesAndPaths(string model, string? expectedId)
        => Assert.Equal(expectedId, ModelCatalog.Find(model)?.ComponentId);

    // ---- unified locator (GGML files) ----------------------------------------------------------

    [Fact] // R7B.1: an installed small resolves to its ABSOLUTE file for realtime/WAV/prewarm
    public void Locator_InstalledSmall_ResolvesAbsoluteFile_AllPurposes()
    {
        using var dir = new TempModelDir();
        var file = dir.Add("ggml-small-q8_0.bin");
        var locator = new WhisperModelLocator(new ModelCatalog(dir.Path), NullLogger<WhisperModelLocator>.Instance);

        foreach (var purpose in new[] { WhisperModelPurpose.Realtime, WhisperModelPurpose.WavRecognition, WhisperModelPurpose.Prewarm })
        {
            var res = locator.Resolve("small", purpose);
            Assert.True(res.IsManagedInstall);
            Assert.Equal(file, res.ModelName);   // absolute file handed to the worker
            Assert.Equal("whisper-small", res.ModelId);
            Assert.Equal(ModelVerificationLevel.RuntimeVerified, res.VerificationLevel);
        }
    }

    [Fact] // R7B.1: SpeechOptionsProvider hands the installed small file to the worker as Model
    public void Provider_UsesInstalledSmall_ForWorker()
    {
        using var dir = new TempModelDir();
        var file = dir.Add("ggml-small-q8_0.bin");
        var locator = new WhisperModelLocator(new ModelCatalog(dir.Path), NullLogger<WhisperModelLocator>.Instance);
        var provider = new SpeechOptionsProvider(new SpeechOptions { Model = "small", Language = "ja" }, contexts: null, locator);

        Assert.Equal(file, provider.ForLanguage("ja", WhisperModelPurpose.Realtime).Model);
        Assert.Equal(file, provider.ForLanguage("ja").Model);
    }

    [Fact] // R7B.1: medium resolves to its own file; small and medium never cross
    public void Locator_Medium_NoCrossover()
    {
        using var dir = new TempModelDir();
        var medium = dir.Add("ggml-medium-q8_0.bin");
        var locator = new WhisperModelLocator(new ModelCatalog(dir.Path), NullLogger<WhisperModelLocator>.Instance);

        var m = locator.Resolve("medium", WhisperModelPurpose.PostMeetingCorrection);
        Assert.True(m.IsManagedInstall);
        Assert.Equal(medium, m.ModelName);
        Assert.Equal("whisper-medium", m.ModelId);

        var s = locator.Resolve("small", WhisperModelPurpose.Realtime);
        Assert.False(s.IsManagedInstall); // small not installed → name passthrough, never the medium file
        Assert.Equal("small", s.ModelName);
        Assert.False(s.Exists);
    }

    [Fact] // a non-pinned GGML file (other quantization, manual copy) is usable but only StructureVerified
    public void Locator_OtherQuantization_IsStructureVerified()
    {
        using var dir = new TempModelDir();
        var file = dir.Add("ggml-small.bin");
        var res = new WhisperModelLocator(new ModelCatalog(dir.Path), NullLogger<WhisperModelLocator>.Instance)
            .Resolve("small", WhisperModelPurpose.Realtime);

        Assert.Equal(file, res.ModelName);
        Assert.Equal(ModelVerificationLevel.StructureVerified, res.VerificationLevel);
    }

    // ---- download coordinator (fake HTTP + fake runtime) ---------------------------------------

    private sealed class FakeRuntimeLoader(ModelRuntimeLoadResult result) : IModelRuntimeLoader
    {
        public int Calls;
        public Task<ModelRuntimeLoadResult> TryLoadAsync(string path, CancellationToken ct)
        {
            Calls++;
            return Task.FromResult(result);
        }
    }

    private sealed class FakeTransport(byte[] payload) : KikuCaption.ComponentManagement.Http.IRawHttpTransport
    {
        public Uri? LastUri;
        public Task<HttpResponseMessage> SendGetAsync(Uri uri, CancellationToken cancellationToken)
        {
            LastUri = uri;
            return Task.FromResult(new HttpResponseMessage(System.Net.HttpStatusCode.OK) { Content = new ByteArrayContent(payload) });
        }
    }

    private static (ModelDownloadCoordinator Coordinator, ModelCatalogEntry Entry, FakeTransport Http, FakeRuntimeLoader Runtime, ModelUsageRegistry Usage)
        MakeCoordinator(string modelDir, ModelRuntimeLoadResult load, byte[]? payload = null, ModelDownloadOptions? options = null)
    {
        payload ??= Enumerable.Range(0, 4096).Select(i => (byte)i).ToArray();
        var sha = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(payload)).ToLowerInvariant();
        var entry = ModelCatalog.Small with { Sha256 = sha, SizeBytes = payload.Length };
        var http = new FakeTransport(payload);
        var runtime = new FakeRuntimeLoader(load);
        var usage = new ModelUsageRegistry();
        var coordinator = new ModelDownloadCoordinator(new ModelCatalog(modelDir),
            new KikuCaption.ComponentManagement.Downloading.SecureDownloader(http), runtime, usage,
            options ?? new ModelDownloadOptions { BaseUrl = "https://mirror.example/whisper/" },
            NullLogger<ModelDownloadCoordinator>.Instance, minModelBytes: 100);
        return (coordinator, entry, http, runtime, usage);
    }

    [Fact] // download → SHA/size verified → whisper.cpp load → installed + RuntimeVerified
    public async Task Coordinator_Download_Verifies_AndInstalls()
    {
        using var dir = new TempModelDir();
        var (coordinator, entry, http, runtime, _) = MakeCoordinator(dir.Path, ModelRuntimeLoadResult.Loaded);
        Assert.False(coordinator.GetStatus(entry).Installed);

        await coordinator.InstallAsync(entry, null, CancellationToken.None);

        Assert.Equal(new Uri("https://mirror.example/whisper/ggml-small-q8_0.bin"), http.LastUri);
        Assert.Equal(1, runtime.Calls);
        var status = coordinator.GetStatus(entry);
        Assert.True(status.Installed);
        Assert.Equal(ModelVerificationLevel.RuntimeVerified, status.VerificationLevel);
        Assert.Equal(Path.Combine(dir.Path, "ggml-small-q8_0.bin"), status.Path);
    }

    [Fact] // a payload whose SHA-256 does not match is rejected and nothing is left behind
    public async Task Coordinator_ShaMismatch_Rejected_NoFile()
    {
        using var dir = new TempModelDir();
        var (coordinator, entry, _, runtime, _) = MakeCoordinator(dir.Path, ModelRuntimeLoadResult.Loaded);
        var tampered = entry with { Sha256 = new string('a', 64) };

        var ex = await Assert.ThrowsAsync<ComponentInstallException>(() => coordinator.InstallAsync(tampered, null, CancellationToken.None));
        Assert.Equal("sha256", ex.Code);
        Assert.Equal(0, runtime.Calls);
        Assert.Empty(Directory.GetFiles(dir.Path));
    }

    [Fact] // whisper.cpp cannot load the file → it is deleted (a bad model never stays installed)
    public async Task Coordinator_RuntimeFailure_DeletesFile()
    {
        using var dir = new TempModelDir();
        var (coordinator, entry, _, _, _) = MakeCoordinator(dir.Path, ModelRuntimeLoadResult.Failed);

        var ex = await Assert.ThrowsAsync<ComponentInstallException>(() => coordinator.InstallAsync(entry, null, CancellationToken.None));
        Assert.Equal("runtime-load", ex.Code);
        Assert.False(coordinator.GetStatus(entry).Installed);
        Assert.Empty(Directory.GetFiles(dir.Path));
    }

    [Fact] // a model in use is never replaced
    public async Task Coordinator_InUse_Refused()
    {
        using var dir = new TempModelDir();
        var (coordinator, entry, http, _, usage) = MakeCoordinator(dir.Path, ModelRuntimeLoadResult.Loaded);
        using var lease = usage.Acquire(entry.ComponentId, WhisperModelPurpose.Realtime);

        var ex = await Assert.ThrowsAsync<ComponentInstallException>(() => coordinator.InstallAsync(entry, null, CancellationToken.None));
        Assert.Equal("in-use", ex.Code);
        Assert.Null(http.LastUri); // no network request was made
    }

    [Theory] // disabled or non-HTTPS source → no source, no request
    [InlineData(false, "https://mirror.example/")]
    [InlineData(true, "http://mirror.example/")]
    [InlineData(true, "")]
    public async Task Coordinator_NoValidSource_NoRequest(bool enabled, string baseUrl)
    {
        using var dir = new TempModelDir();
        var (coordinator, entry, http, _, _) = MakeCoordinator(dir.Path, ModelRuntimeLoadResult.Loaded,
            options: new ModelDownloadOptions { Enabled = enabled, BaseUrl = baseUrl });

        Assert.False(coordinator.RemoteConfigured);
        var ex = await Assert.ThrowsAsync<ComponentInstallException>(() => coordinator.InstallAsync(entry, null, CancellationToken.None));
        Assert.Equal("no-source", ex.Code);
        Assert.Null(http.LastUri);
    }

    [Fact] // REAL network (opt-in KIKU_REAL_DOWNLOAD=1): HTTPS + per-hop redirects + pinned SHA via the app's DI
    public async Task Real_Download_SmallFromHuggingFace_VerifiesAndLoads()
    {
        if (Environment.GetEnvironmentVariable("KIKU_REAL_DOWNLOAD") != "1") return;

        var services = new Microsoft.Extensions.DependencyInjection.ServiceCollection();
        Microsoft.Extensions.DependencyInjection.LoggingServiceCollectionExtensions.AddLogging(services);
        KikuCaption.ComponentManagement.DependencyInjection.ComponentManagementServiceCollectionExtensions
            .AddComponentManagement(services, new KikuCaption.ComponentManagement.Configuration.RemoteResourceOptions());
        using var sp = Microsoft.Extensions.DependencyInjection.ServiceCollectionContainerBuilderExtensions.BuildServiceProvider(services);
        var downloader = Microsoft.Extensions.DependencyInjection.ServiceProviderServiceExtensions
            .GetRequiredService<KikuCaption.ComponentManagement.Downloading.SecureDownloader>(sp);

        var exe = KikuCaption.Speech.Worker.NativeWhisperWorker.LocateExecutable(AppContext.BaseDirectory);
        var runtime = exe is null
            ? (IModelRuntimeLoader)new FakeRuntimeLoader(ModelRuntimeLoadResult.RuntimeUnavailable)
            : new NativeModelRuntimeLoader(new KikuCaption.Speech.Worker.WhisperWorkerOptions { WorkerExecutable = exe },
                NullLogger<NativeModelRuntimeLoader>.Instance);

        using var dir = new TempModelDir();
        var coordinator = new ModelDownloadCoordinator(new ModelCatalog(dir.Path), downloader, runtime,
            new ModelUsageRegistry(), new ModelDownloadOptions(), NullLogger<ModelDownloadCoordinator>.Instance);
        var phases = new List<string>();
        await coordinator.InstallAsync(ModelCatalog.Small, new SyncProgress(p => { if (!phases.Contains(p.PhaseKey)) phases.Add(p.PhaseKey); }),
            CancellationToken.None);

        var status = coordinator.GetStatus(ModelCatalog.Small);
        Assert.True(status.Installed);
        Assert.Equal(ModelCatalog.Small.SizeBytes, status.SizeBytes);
        Assert.Equal(ModelVerificationLevel.RuntimeVerified, status.VerificationLevel);
        Assert.Equal(new[] { ComponentInstallPhases.Downloading, ComponentInstallPhases.Verifying }, phases);
    }

    private sealed class SyncProgress(Action<ComponentInstallProgress> report) : IProgress<ComponentInstallProgress>
    {
        public void Report(ComponentInstallProgress value) => report(value);
    }

    [Fact] // the pinned catalog matches the official whisper.cpp files
    public void Catalog_PinsOfficialHashes()
    {
        Assert.Equal("ggml-small-q8_0.bin", ModelCatalog.Small.FileName);
        Assert.Equal(264_464_607L, ModelCatalog.Small.SizeBytes);
        Assert.Equal("ggml-medium-q8_0.bin", ModelCatalog.Medium.FileName);
        Assert.Equal(823_369_779L, ModelCatalog.Medium.SizeBytes);
        Assert.All(new[] { ModelCatalog.Small, ModelCatalog.Medium },
            e => Assert.True(KikuCaption.ComponentManagement.Security.ResourceSecurity.IsValidSha256(e.Sha256)));
    }

    // ---- helpers -------------------------------------------------------------------------------

    private sealed class TempModelDir : IDisposable
    {
        public string Path { get; } = System.IO.Path.Combine(System.IO.Path.GetTempPath(), "kiku_ggml_" + Guid.NewGuid().ToString("N"));

        public TempModelDir() => Directory.CreateDirectory(Path);

        public string Add(string fileName)
        {
            var file = System.IO.Path.Combine(Path, fileName);
            File.WriteAllBytes(file, new byte[1000]);
            return file;
        }

        public void Dispose()
        {
            try { Directory.Delete(Path, true); } catch { /* best effort */ }
        }
    }
}
