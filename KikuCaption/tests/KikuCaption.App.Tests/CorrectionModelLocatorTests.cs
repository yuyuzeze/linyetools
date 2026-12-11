using System.IO;
using KikuCaption.App.Services;
using KikuCaption.Speech.Worker;
using Xunit;

namespace KikuCaption.App.Tests;

public sealed class CorrectionModelLocatorTests : IDisposable
{
    private readonly string _root = Path.Combine(Path.GetTempPath(), "kiku-medium", Guid.NewGuid().ToString("N"));

    public CorrectionModelLocatorTests() => Directory.CreateDirectory(_root);

    [Fact]
    public void MissingModel_IsUnavailable()
    {
        var result = Locator().Check();
        Assert.False(result.IsAvailable);
        Assert.Null(result.ModelPath);
        Assert.Equal(_root, result.CacheRoot); // shown to the user as "put the file here"
    }

    [Fact]
    public void PinnedMediumFile_IsAvailable()
    {
        var file = Touch("ggml-medium-q8_0.bin");
        var result = Locator().Check();
        Assert.True(result.IsAvailable);
        Assert.Equal(file, result.ModelPath);
    }

    [Fact] // any quantization the worker accepts counts (q8_0 preferred)
    public void OtherQuantization_IsAvailable_Q8Preferred()
    {
        var plain = Touch("ggml-medium.bin");
        Assert.Equal(plain, Locator().Check().ModelPath);
        var q8 = Touch("ggml-medium-q8_0.bin");
        Assert.Equal(q8, Locator().Check().ModelPath);
    }

    [Fact] // the small model never stands in for medium
    public void OnlySmall_IsUnavailable()
    {
        Touch("ggml-small-q8_0.bin");
        Assert.False(Locator().Check().IsAvailable);
    }

    private CorrectionModelLocator Locator() => new(new WhisperWorkerOptions { ModelDirectory = _root });

    private string Touch(string name)
    {
        var path = Path.Combine(_root, name);
        File.WriteAllBytes(path, [1]);
        return path;
    }

    public void Dispose()
    {
        if (Directory.Exists(_root)) Directory.Delete(_root, true);
    }
}
