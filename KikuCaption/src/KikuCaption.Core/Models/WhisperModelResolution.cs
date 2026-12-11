namespace KikuCaption.Core.Models;

/// <summary>Why a model is being resolved — the four entry points that load a Whisper model.</summary>
public enum WhisperModelPurpose
{
    /// <summary>Live realtime caption recognition (small).</summary>
    Realtime,

    /// <summary>WAV/file recognition (small).</summary>
    WavRecognition,

    /// <summary>Background prewarm of the realtime model (small).</summary>
    Prewarm,

    /// <summary>Post-meeting corrected-caption re-transcription (medium).</summary>
    PostMeetingCorrection
}

/// <summary>How thoroughly an installed model has been verified.</summary>
public enum ModelVerificationLevel
{
    /// <summary>Not verified (no receipt / unknown).</summary>
    None,

    /// <summary>The model file is present and a plausible size — but not runtime-loaded.</summary>
    StructureVerified,

    /// <summary>Actually loaded by whisper.cpp (kiku-worker --check-model) successfully.</summary>
    RuntimeVerified,

    /// <summary>A runtime load was attempted and failed.</summary>
    Failed
}

/// <summary>
/// The single result of resolving a model name to a concrete location (R7B.1).
/// <see cref="ModelName"/> is what is sent to the worker; when <see cref="IsManagedInstall"/> is true
/// it is the ABSOLUTE path of the installed GGML file, so the worker loads exactly that file.
/// </summary>
public sealed record WhisperModelResolution(
    string ModelId,
    string ModelName,
    string ResolvedPath,
    bool IsManagedInstall,
    ModelVerificationLevel VerificationLevel,
    bool Exists);
