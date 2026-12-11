using KikuCaption.Core.Enums;
using KikuCaption.Core.Models;
using KikuCaption.Infrastructure.Configuration;
using KikuCaption.Infrastructure.Diagnostics;
using KikuCaption.Speech.Worker;

namespace KikuCaption.App.Diagnostics;

/// <summary>
/// Verifies the real-time GGML model (<c>models/whisper-cpp/ggml-small*.bin</c>) is installed.
/// Required for captioning (red when absent) — UNLESS local speech recognition is off (UI-R6A), when
/// it is a skipped/informational row. The model section on the same page offers the download.
/// </summary>
public sealed class WhisperModelProbe : IEnvironmentProbe
{
    private readonly WhisperWorkerOptions _worker;
    private readonly UserSettingsStore _settings;

    public WhisperModelProbe(WhisperWorkerOptions worker, UserSettingsStore settings)
    {
        _worker = worker;
        _settings = settings;
    }

    public DependencyKind Kind => DependencyKind.WhisperModel;
    public string DisplayName => "Whisper small 模型";

    public Task<DependencyCheckResult> ProbeAsync(CancellationToken cancellationToken)
    {
        // UI-R6A: recording-only mode does not need the model — report it as skipped, not missing.
        if (!_settings.Load().Settings.EnableSpeechRecognition)
        {
            return Task.FromResult(new DependencyCheckResult
            {
                Kind = Kind,
                Name = DisplayName,
                IsRequired = false,
                Skipped = true,
                Status = EnvironmentCheckStatus.Ok,
                MessageCode = "EnvMsg.Skipped.RecordingMode"
            });
        }

        var file = _worker.ResolveModel("small");
        bool present = file is not null;
        var dir = file ?? _worker.ModelDirectory;

        var result = present
            ? new DependencyCheckResult
            {
                Kind = Kind,
                Name = DisplayName,
                IsRequired = true,
                Status = EnvironmentCheckStatus.Ok,
                ResolvedPath = dir,
                MessageCode = "EnvMsg.Model.Ok"
            }
            : new DependencyCheckResult
            {
                Kind = Kind,
                Name = DisplayName,
                IsRequired = true,
                Status = EnvironmentCheckStatus.Missing,
                ResolvedPath = dir,
                MessageCode = "EnvMsg.Model.Missing",
                RemediationCode = "EnvRem.Model.Missing"
            };

        return Task.FromResult(result);
    }
}
