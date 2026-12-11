using System.Globalization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Threading;
using KikuCaption.App.Localization;
using KikuCaption.App.Playback;

namespace KikuCaption.App.Views;

/// <summary>
/// Meeting replay window. Playback uses WPF's built-in <see cref="MediaElement"/> (Windows Media
/// Foundation decoders), so no third-party player runtime is bundled. Recordings are our own
/// H.264/AAC MP4 files, which every non-N Windows edition decodes out of the box.
/// </summary>
public partial class MeetingPlaybackWindow : Window
{
    private readonly MeetingPlaybackViewModel _viewModel;
    private readonly DispatcherTimer _timer;
    private bool _isPlaying;
    private bool _ended;
    private bool _failed;
    private bool _disposed;

    public MeetingPlaybackWindow(MeetingPlaybackSession session)
    {
        InitializeComponent();
        _viewModel = new MeetingPlaybackViewModel(session);
        DataContext = _viewModel;

        _timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(200) };
        _timer.Tick += Timer_Tick;
        Player.Source = new Uri(session.MediaPath, UriKind.Absolute);
        ContentRendered += PlaybackWindow_ContentRendered;
        Closed += (_, _) => DisposePlayer();
    }

    private void PlaybackWindow_ContentRendered(object? sender, EventArgs e)
    {
        if (_disposed || _failed) return;
        Play();
        _timer.Start();
    }

    private void Player_MediaOpened(object sender, RoutedEventArgs e)
    {
        if (Player.NaturalDuration.HasTimeSpan)
            _viewModel.DurationMilliseconds = (long)Player.NaturalDuration.TimeSpan.TotalMilliseconds;
    }

    private void Player_MediaEnded(object sender, RoutedEventArgs e)
    {
        _ended = true;
        Player.Pause();
        SetPlaying(false);
    }

    private void Player_MediaFailed(object? sender, ExceptionRoutedEventArgs e)
    {
        // Typically a missing system media component (Windows N edition, or Windows Media Player
        // removed). Never show the media path or the raw exception text.
        if (_failed || _disposed) return;
        _failed = true;
        _timer.Stop();
        SetPlaying(false);
        MessageBox.Show(this, LocalizationService.Instance["Playback.EngineMissing"],
            LocalizationService.Instance["Playback.Title"], MessageBoxButton.OK, MessageBoxImage.Warning);
        Close();
    }

    private void Timer_Tick(object? sender, EventArgs e)
    {
        _viewModel.PositionMilliseconds = Math.Max(0, (long)Player.Position.TotalMilliseconds);
        if (Player.NaturalDuration.HasTimeSpan)
            _viewModel.DurationMilliseconds = (long)Player.NaturalDuration.TimeSpan.TotalMilliseconds;
        if (_viewModel.ActiveCaption is { } active)
            CaptionList.ScrollIntoView(active);
    }

    private void Play()
    {
        if (_failed) return;
        if (_ended)
        {
            Player.Position = TimeSpan.Zero;
            _ended = false;
        }
        Player.Play();
        SetPlaying(true);
    }

    private void Pause()
    {
        Player.Pause();
        SetPlaying(false);
    }

    private void SetPlaying(bool playing)
    {
        _isPlaying = playing;
        _viewModel.IsPlaying = playing;
        PlayPauseButton.Content = LocalizationService.Instance[playing ? "Playback.Pause" : "Playback.Play"];
    }

    private void PlayPause_Click(object sender, RoutedEventArgs e)
    {
        if (_isPlaying) Pause();
        else Play();
    }

    private void Stop_Click(object sender, RoutedEventArgs e)
    {
        Player.Stop();
        _ended = false;
        SetPlaying(false);
        _viewModel.PositionMilliseconds = 0;
    }

    private void Caption_MouseLeftButtonUp(object sender, MouseButtonEventArgs e)
    {
        if ((sender as FrameworkElement)?.DataContext is not PlaybackCaptionViewModel caption) return;
        SeekToCaption(caption);
    }

    private void SearchPlayback_Click(object sender, RoutedEventArgs e)
    {
        var sources = _viewModel.Captions.Select(caption => new CaptionSearchSource(
            caption.TimeText, caption.Text, caption.Translation, caption));
        var dialog = new CaptionSearchDialog(sources) { Owner = this };
        if (dialog.ShowDialog() != true || dialog.SelectedResult?.Target is not PlaybackCaptionViewModel selected)
            return;

        CaptionList.SelectedItem = selected;
        CaptionList.ScrollIntoView(selected);
        SeekToCaption(selected);
    }

    private void SeekToCaption(PlaybackCaptionViewModel caption)
    {
        SeekTo(_viewModel.SeekTarget(caption));
        if (!_isPlaying) Play();
    }

    private void PositionSlider_MouseLeftButtonUp(object sender, MouseButtonEventArgs e)
    {
        SeekTo(TimeSpan.FromMilliseconds(PositionSlider.Value));
    }

    private void SeekTo(TimeSpan target)
    {
        if (target < TimeSpan.Zero) target = TimeSpan.Zero;
        _ended = false;
        Player.Position = target;
        _viewModel.PositionMilliseconds = (long)target.TotalMilliseconds;
    }

    private void CaptionEarlier_Click(object sender, RoutedEventArgs e) => _viewModel.AdjustCaptionOffset(-0.5);

    private void CaptionOffsetReset_Click(object sender, RoutedEventArgs e) => _viewModel.CaptionOffsetSeconds = 0;

    private void CaptionLater_Click(object sender, RoutedEventArgs e) => _viewModel.AdjustCaptionOffset(0.5);

    private void RateBox_SelectionChanged(object sender, SelectionChangedEventArgs e)
    {
        // Fires during InitializeComponent (SelectedIndex="1") before Player/_viewModel exist.
        if (Player is null || _viewModel is null || RateBox.SelectedItem is not ComboBoxItem item) return;
        if (double.TryParse(item.Tag?.ToString(), NumberStyles.Float, CultureInfo.InvariantCulture, out var rate))
        {
            Player.SpeedRatio = rate;
            _viewModel.PlaybackRate = (float)rate;
        }
    }

    private void DisposePlayer()
    {
        if (_disposed) return;
        _disposed = true;
        _timer.Stop();
        Player.Stop();
        Player.Close();
        Player.Source = null;
    }
}
