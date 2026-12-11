using KikuCaption.Core.Enums;
using KikuCaption.Core.Models;
using KikuCaption.Infrastructure.Configuration;
using KikuCaption.Infrastructure.Diagnostics;
using KikuCaption.Speech.Worker;

namespace KikuCaption.App.Diagnostics;

/// <summary>
/// Verifies the Rust speech worker (<c>tools/kiku-worker/kiku-worker.exe</c>) is present. It is
/// required for captioning, so its absence is blocking (red) — UNLESS local speech recognition is
/// turned off (UI-R6A), in which case it is a skipped/informational row that never affects overall
/// health. Only cheap facts (file existence) are checked; the model load is validated when recognition
/// starts.
/// </summary>
public sealed class WhisperWorkerProbe : IEnvironmentProbe
{
    private readonly WhisperWorkerOptions _worker;
    private readonly UserSettingsStore _settings;

    public WhisperWorkerProbe(WhisperWorkerOptions worker, UserSettingsStore settings)
    {
        _worker = worker;
        _settings = settings;
    }

    public DependencyKind Kind => DependencyKind.WhisperWorker;
    public string DisplayName => "语音识别程序 (kiku-worker)";

    public Task<DependencyCheckResult> ProbeAsync(CancellationToken cancellationToken)
    {
        // UI-R6A: recording-only mode does not need the worker — report it as skipped, not missing.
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

        var result = _worker.HasExecutable
            ? new DependencyCheckResult
            {
                Kind = Kind,
                Name = DisplayName,
                IsRequired = true,
                Status = EnvironmentCheckStatus.Ok,
                DetectedVersion = "whisper.cpp",
                ResolvedPath = _worker.WorkerExecutable,
                MessageCode = "EnvMsg.Worker.Ok"
            }
            : new DependencyCheckResult
            {
                Kind = Kind,
                Name = DisplayName,
                IsRequired = true,
                Status = EnvironmentCheckStatus.Missing,
                ResolvedPath = _worker.WorkerExecutable,
                MessageCode = "EnvMsg.Worker.Missing",
                RemediationCode = "EnvRem.Worker.Missing"
            };

        return Task.FromResult(result);
    }
}
