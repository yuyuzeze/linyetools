//! Command-line shape. Environment variables are read in [`crate::config`], not by clap, so tests
//! can supply them without touching the process environment (and so a key is never echoed by
//! clap's env display).

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

use crate::config::{ApiOverride, PathFlags};
use crate::local::LocalHotwords;

#[derive(Parser)]
#[command(
    name = "kiku-cli",
    version,
    about = "本地转写 16 kHz WAV，或调用字幕用的 ASR / 翻译 / 语音合成 / 术语提取 API。密钥不会被打印。"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// sherpa-onnx 运行库目录（sherpa-onnx-c-api 与 onnxruntime）。
    /// 默认 `<exe>/tools/sherpa-onnx`，该目录不存在时用 `./tools/sherpa-onnx`。
    #[arg(long, global = true)]
    runtime_dir: Option<PathBuf>,

    /// 模型目录。默认 `<exe>/models/sherpa`。
    #[arg(long, global = true)]
    model_dir: Option<PathBuf>,

    /// 日语本地 CTC 模型（覆盖模型目录中的 model.int8.onnx）。英语、中文模型按模型目录的布局查找。
    #[arg(long, global = true)]
    model: Option<PathBuf>,

    /// 日语 CTC 的 tokens.txt（覆盖模型目录中的同名文件）。
    #[arg(long, global = true)]
    tokens: Option<PathBuf>,

    /// Silero VAD 模型（覆盖模型目录中的 silero_vad.onnx）。
    #[arg(long, global = true)]
    vad: Option<PathBuf>,

    /// 说话人嵌入模型（覆盖模型目录中的 3D-Speaker CAM++ 文件）。
    #[arg(long, global = true)]
    speaker_model: Option<PathBuf>,

    /// 本地模式的热词文件（UTF-8，每行一个词，可写 `词 :2.5` 单独指定分数，`#` 开头为注释）。
    /// 日语改用 ort + 热词 prefix beam search，英语改用 sherpa modified beam search；
    /// 中文模型不支持热词解码，热词只用于替换。
    #[arg(long, global = true)]
    hotwords: Option<PathBuf>,

    /// 热词默认分数（每个 token 的加分，自然对数）。默认日语 3.0、英语 1.5。
    #[arg(long, global = true)]
    hotword_score: Option<f32>,

    /// 读取桌面版的 settings.json 与 DPAPI 密钥（Windows）：每个功能用桌面版为它选的服务商和模型。
    /// 参数和环境变量仍然优先。
    #[arg(long, global = true)]
    pub use_app_settings: bool,
    /// 配合 --use-app-settings：所有功能改用这个服务商（ID、名称或预设 id，如 azure）。服务商类型不同时，
    /// 模型、协议和音色取该预设的推荐值（仍可用 --asr-model 等覆盖）。
    #[arg(long, global = true)]
    pub provider: Option<String>,

    /// ASR Endpoint。也可用环境变量 KIKU_ASR_ENDPOINT。
    #[arg(long, global = true)]
    asr_endpoint: Option<String>,

    /// ASR 模型名。也可用环境变量 KIKU_ASR_MODEL。
    #[arg(long, global = true)]
    asr_model: Option<String>,

    /// ASR API Key。请优先用环境变量 KIKU_ASR_API_KEY，避免出现在进程命令行中。不会被打印。
    #[arg(long, global = true)]
    asr_api_key: Option<String>,

    /// ASR 认证：Bearer、ApiKeyHeader 或 None。也可用环境变量 KIKU_ASR_AUTH_MODE。
    #[arg(long, global = true)]
    asr_auth_mode: Option<String>,
    /// ASR 协议：chat-audio（默认，聊天接口 + input_audio）、qwen-asr、openai-transcriptions、
    /// azure-fast-transcription、azure-short-audio。也可用环境变量 KIKU_ASR_PROTOCOL。
    /// --asr-endpoint 是该协议的完整请求 URL。
    #[arg(long, global = true)]
    asr_protocol: Option<String>,

    /// 翻译 Endpoint。也可用环境变量 KIKU_TRANSLATION_ENDPOINT。
    #[arg(long, global = true)]
    translation_endpoint: Option<String>,

    /// 翻译模型名。也可用环境变量 KIKU_TRANSLATION_MODEL。
    #[arg(long, global = true)]
    translation_model: Option<String>,

    /// 翻译 API Key。请优先用环境变量 KIKU_TRANSLATION_API_KEY。不会被打印。
    #[arg(long, global = true)]
    translation_api_key: Option<String>,
    /// 会议要点（纪要）Endpoint，用于 `extract`。也可用环境变量 KIKU_SUMMARY_ENDPOINT。
    #[arg(long, global = true)]
    summary_endpoint: Option<String>,
    /// 会议要点（纪要）模型名。也可用环境变量 KIKU_SUMMARY_MODEL。
    #[arg(long, global = true)]
    summary_model: Option<String>,
    /// 会议要点（纪要）API Key。请优先用环境变量 KIKU_SUMMARY_API_KEY。不会被打印。
    #[arg(long, global = true)]
    summary_api_key: Option<String>,
    /// 语音合成的完整请求 URL。也可用环境变量 KIKU_TTS_ENDPOINT。
    #[arg(long, global = true)]
    tts_endpoint: Option<String>,
    /// 语音合成模型名。也可用环境变量 KIKU_TTS_MODEL。
    #[arg(long, global = true)]
    tts_model: Option<String>,
    /// 语音合成 API Key。请优先用环境变量 KIKU_TTS_API_KEY。不会被打印。
    #[arg(long, global = true)]
    tts_api_key: Option<String>,
    /// 语音合成协议：openai-speech（默认）、dashscope-tts、azure-tts。也可用环境变量 KIKU_TTS_PROTOCOL。
    #[arg(long, global = true)]
    tts_protocol: Option<String>,
}

#[derive(Subcommand)]
pub enum Command {
    /// 转写一个 16 kHz、单声道、signed 16-bit PCM WAV。
    Transcribe {
        /// WAV 路径。
        wav: PathBuf,
        /// `local`：本机 CTC。`api`：按 VAD 切段调用 ASR API。
        #[arg(long, value_enum)]
        mode: TranscribeMode,
        /// 识别语言：`ja`、`zh`、`en` 或 `auto`。本地模式按语言选模型，`auto` 按 ja 处理。
        /// API 模式的 `auto` 不指定语言。默认 ja；`--use-app-settings` 时默认用设置里的识别语言
        /// （本地模式用本地识别语言）。
        #[arg(long)]
        language: Option<String>,
        /// 标说话人（S1、S2…）。与 `--no-speakers` 互斥，后出现的为准。
        #[arg(long, action = clap::ArgAction::SetTrue, overrides_with = "no_speakers")]
        speakers: bool,
        /// 不标说话人。
        #[arg(long, action = clap::ArgAction::SetTrue, overrides_with = "speakers")]
        no_speakers: bool,
        /// 输出格式，默认 txt。说话人写法与桌面版导出一致。
        #[arg(long, value_enum, default_value = "txt")]
        format: OutputFormat,
        /// 写入文件。省略则写到标准输出。进度始终在标准错误。
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 按真实墙钟把音频送进桌面版同一条字幕管线（本地，或云端流式识别），测量 final / partial 延迟。
    Realtime {
        /// 16 kHz 单声道 WAV，或其他可由 ffmpeg 解码的音频。
        input: PathBuf,
        /// `local`（默认）：本机 CTC。`api`：云端流式识别（百炼 qwen3-asr-flash-realtime），
        /// 需要 `--use-app-settings`；服务商没有选流式协议时用它预设的流式模型。会产生少量费用。
        #[arg(long, value_enum, default_value = "local")]
        engine: RealtimeEngine,
        /// 识别语言：`ja`、`en` 或 `zh`。本地引擎按它选模型。默认 ja；`--use-app-settings`
        /// 时默认用设置里的本地识别语言（`--engine api` 用识别语言）。
        #[arg(long)]
        language: Option<String>,
        /// 只使用开头的这么多秒。默认 300（5 分钟）。
        #[arg(long, default_value_t = 300.0)]
        seconds: f64,
        /// 对照文本。给出时按与 asr-bench/common/score.py 相同的规范化计算 CER。
        #[arg(long)]
        reference: Option<PathBuf>,
        /// 输入不是 16 kHz 单声道 WAV 时使用的 ffmpeg.exe。
        #[arg(long)]
        ffmpeg: Option<PathBuf>,
        /// 测量结果 JSON。省略则写到临时目录并在标准错误打印路径。
        #[arg(long)]
        out: Option<PathBuf>,
        /// 标说话人。默认开启（与桌面版默认一致）。
        #[arg(long, action = clap::ArgAction::SetTrue, overrides_with = "no_speakers")]
        speakers: bool,
        /// 不标说话人。
        #[arg(long, action = clap::ArgAction::SetTrue, overrides_with = "speakers")]
        no_speakers: bool,
    },
    /// 用一份字幕 JSON 模拟会议进行中的滚动纪要（12 行 / 150 秒触发，滚动用快速模型，最后用纪要模型收尾），
    /// 与桌面版同一套 Prompt、分块和合并。需要 `--use-app-settings`（纪要 API）。会产生费用。
    Minutes {
        /// `transcribe --format json` 的输出，或会议目录里的 transcript.json。
        transcript: PathBuf,
        /// 输出目录：minutes.json、meeting-minutes.md，以及 `--trace` 时的 trace.jsonl。
        #[arg(long)]
        out: PathBuf,
        /// 只用从这一秒开始的字幕。
        #[arg(long, default_value_t = 0.0)]
        from: f64,
        /// 只用这一秒之前开始的字幕。
        #[arg(long)]
        to: Option<f64>,
        /// 纪要语言：zh、ja、en。默认跟随设置（纪要输出语言，否则界面语言）。
        #[arg(long)]
        language: Option<String>,
        /// 会议形式：group（默认）或 single。
        #[arg(long, default_value = "group")]
        meeting_type: String,
        /// 收尾用的纪要模型。默认用设置里的。
        #[arg(long)]
        summary_model: Option<String>,
        /// 滚动用的快速模型。默认按服务商预设（百炼 qwen-flash）。
        #[arg(long)]
        fast_model: Option<String>,
        /// 不跑收尾。
        #[arg(long)]
        no_final: bool,
        /// 把每次请求的用户消息和原始回复写进 trace.jsonl（不含密钥）。
        #[arg(long)]
        trace: bool,
    },
    /// 向 ASR API 发送 1 秒测试音，打印延迟与识别字数。不发送会议音频，不打印密钥。
    TestApi {
        /// 测试用的语言提示：`ja`、`zh`、`en` 或 `auto`。默认 ja。
        #[arg(long)]
        language: Option<String>,
    },
    /// 合成一段文字，写成音频文件（通常是 WAV）。用于测试语音合成设置。
    Tts {
        /// 要合成的文字。
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// 输出文件，例如 speech.wav。
        #[arg(long)]
        out: PathBuf,
        /// 音色（openai-speech 如 alloy，dashscope-tts 如 Cherry，azure-tts 如 ja-JP-NanamiNeural）。
        /// 也可用环境变量 KIKU_TTS_VOICE。
        #[arg(long)]
        voice: Option<String>,
    },
    /// 翻译一句文本。走与桌面版相同的 Prompt（`prompt_version_for`）。
    Translate {
        /// 要翻译的文本。
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// 来源语言。默认 ja；`--use-app-settings` 且未指定时用设置里的识别语言（`auto` 仍回落到 ja）。
        #[arg(long)]
        from: Option<String>,
        /// 目标语言。默认 zh；`--use-app-settings` 且未指定时跟随界面语言。
        #[arg(long)]
        to: Option<String>,
        /// 术语表：逗号分隔的正确拼写（如 `--glossary "Kirin,Milvus"`），可重复给出。
        /// 省略时没有术语表，Prompt 与没有词典的桌面版一致。
        #[arg(long, value_delimiter = ',')]
        glossary: Vec<String>,
        /// 已知误识别：`听到的形式=正确拼写`（如 `--hint "ミルバス=Milvus"`），可重复给出。
        #[arg(long)]
        hint: Vec<String>,
    },
    /// 从会前资料（.txt / .md / .docx / .pptx）本地提取文字，再让会议要点（纪要）API 提取术语。
    /// 走与桌面版相同的 Prompt；文字只发给该服务商，不保存。
    Extract {
        /// 资料文件，可多个。
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// 只打印本地提取的文字，不调用 API。
        #[arg(long)]
        text_only: bool,
        /// 以 JSON 输出术语（默认每行一个）。
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TranscribeMode {
    Local,
    Api,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum RealtimeEngine {
    Local,
    Api,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Txt,
    Srt,
    Json,
}

impl Cli {
    pub(crate) fn path_flags(&self) -> PathFlags {
        PathFlags {
            runtime_dir: self.runtime_dir.clone(),
            model_dir: self.model_dir.clone(),
            model: self.model.clone(),
            tokens: self.tokens.clone(),
            vad: self.vad.clone(),
            speaker_model: self.speaker_model.clone(),
        }
    }

    pub(crate) fn local_hotwords(&self) -> LocalHotwords {
        LocalHotwords { file: self.hotwords.clone(), score: self.hotword_score }
    }

    pub(crate) fn asr_override(&self) -> ApiOverride {
        ApiOverride {
            endpoint: self.asr_endpoint.clone(),
            model: self.asr_model.clone(),
            api_key: self.asr_api_key.clone(),
            auth_mode: self.asr_auth_mode.clone(),
            protocol: self.asr_protocol.clone(),
            voice: None,
        }
    }

    pub(crate) fn tts_override(&self, voice: Option<String>) -> ApiOverride {
        ApiOverride {
            endpoint: self.tts_endpoint.clone(),
            model: self.tts_model.clone(),
            api_key: self.tts_api_key.clone(),
            auth_mode: None,
            protocol: self.tts_protocol.clone(),
            voice,
        }
    }

    pub(crate) fn translation_override(&self) -> ApiOverride {
        ApiOverride {
            endpoint: self.translation_endpoint.clone(),
            model: self.translation_model.clone(),
            api_key: self.translation_api_key.clone(),
            auth_mode: None,
            protocol: None,
            voice: None,
        }
    }

    pub(crate) fn summary_override(&self) -> ApiOverride {
        ApiOverride {
            endpoint: self.summary_endpoint.clone(),
            model: self.summary_model.clone(),
            api_key: self.summary_api_key.clone(),
            auth_mode: None,
            protocol: None,
            voice: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn parses_hotword_flags() {
        let cli = parse(&["kiku-cli", "transcribe", "a.wav", "--mode", "local", "--hotwords", "h.txt", "--hotword-score", "2.5"]);
        let h = cli.local_hotwords();
        assert_eq!((h.file.unwrap(), h.score), (PathBuf::from("h.txt"), Some(2.5)));
        let cli = parse(&["kiku-cli", "realtime", "clip.wav"]);
        let h = cli.local_hotwords();
        assert_eq!((h.file, h.score), (None, None));
    }

    #[test]
    fn parses_transcribe_flags() {
        let cli = parse(&[
            "kiku-cli",
            "--runtime-dir",
            "rt",
            "--model-dir",
            "md",
            "transcribe",
            "clip.wav",
            "--mode",
            "local",
            "--language",
            "ja",
            "--no-speakers",
            "--format",
            "srt",
            "--out",
            "out.srt",
            "--model",
            "m.onnx",
            "--tokens",
            "tokens.txt",
            "--vad",
            "vad.onnx",
            "--speaker-model",
            "spk.onnx",
        ]);
        let paths = cli.path_flags();
        let Command::Transcribe {
            wav,
            mode,
            language,
            speakers,
            no_speakers,
            format,
            out,
        } = cli.command
        else {
            panic!("transcribe");
        };
        assert_eq!(wav, PathBuf::from("clip.wav"));
        assert_eq!(mode, TranscribeMode::Local);
        assert_eq!(language.as_deref(), Some("ja"));
        assert!(!speakers && no_speakers);
        assert_eq!(format, OutputFormat::Srt);
        assert_eq!(out.unwrap(), PathBuf::from("out.srt"));
        assert_eq!(paths.runtime_dir.unwrap(), PathBuf::from("rt"));
        assert_eq!(paths.model_dir.unwrap(), PathBuf::from("md"));
        assert_eq!(paths.model.unwrap(), PathBuf::from("m.onnx"));
        assert_eq!(paths.tokens.unwrap(), PathBuf::from("tokens.txt"));
        assert_eq!(paths.vad.unwrap(), PathBuf::from("vad.onnx"));
        assert_eq!(paths.speaker_model.unwrap(), PathBuf::from("spk.onnx"));
    }

    #[test]
    fn last_speaker_flag_wins_and_api_mode_parses() {
        let cli = parse(&[
            "kiku-cli",
            "transcribe",
            "a.wav",
            "--mode",
            "api",
            "--no-speakers",
            "--speakers",
        ]);
        let Command::Transcribe {
            mode,
            speakers,
            no_speakers,
            format,
            ..
        } = cli.command
        else {
            panic!("transcribe")
        };
        assert_eq!(mode, TranscribeMode::Api);
        assert!(speakers && !no_speakers);
        assert_eq!(format, OutputFormat::Txt);
    }

    #[test]
    fn parses_realtime_and_defaults_to_five_minutes() {
        let cli = parse(&["kiku-cli", "--model-dir", "md", "realtime", "clip.mp3", "--reference", "ref.txt", "--language", "en"]);
        assert_eq!(cli.path_flags().model_dir.unwrap(), PathBuf::from("md"));
        let Command::Realtime { input, engine, language, seconds, reference, speakers, no_speakers, ffmpeg, out } = cli.command else {
            panic!("realtime");
        };
        assert_eq!(engine, RealtimeEngine::Local);
        assert_eq!(input, PathBuf::from("clip.mp3"));
        assert_eq!(language.as_deref(), Some("en"));
        assert_eq!(seconds, 300.0);
        assert_eq!(reference.unwrap(), PathBuf::from("ref.txt"));
        assert!(!speakers && !no_speakers);
        assert!(ffmpeg.is_none() && out.is_none());
        let cli = parse(&["kiku-cli", "--use-app-settings", "realtime", "clip.wav", "--engine", "api"]);
        assert!(matches!(cli.command, Command::Realtime { engine: RealtimeEngine::Api, .. }));
    }

    #[test]
    fn parses_test_api_and_translate() {
        let cli = parse(&[
            "kiku-cli",
            "--use-app-settings",
            "--asr-model",
            "m",
            "test-api",
            "--language",
            "zh",
        ]);
        assert!(cli.use_app_settings);
        assert_eq!(cli.asr_override().model.as_deref(), Some("m"));
        assert!(matches!(cli.command, Command::TestApi { language: Some(ref l) } if l == "zh"));

        let cli = parse(&[
            "kiku-cli",
            "translate",
            "こんにちは",
            "--from",
            "ja",
            "--to",
            "zh",
            "--glossary",
            "Kirin,Milvus",
            "--glossary",
            "EKS",
            "--hint",
            "ミルバス=Milvus",
        ]);
        assert!(matches!(cli.command, Command::Translate { text, from, to, glossary, hint }
            if text == "こんにちは" && from.as_deref() == Some("ja") && to.as_deref() == Some("zh")
                && glossary == ["Kirin", "Milvus", "EKS"] && hint == ["ミルバス=Milvus"]));
        // Without the flags there is no glossary: the prompt stays the versioned one.
        let cli = parse(&["kiku-cli", "translate", "こんにちは"]);
        assert!(matches!(cli.command, Command::Translate { glossary, hint, .. } if glossary.is_empty() && hint.is_empty()));

        let cli = parse(&["kiku-cli", "extract", "a.docx", "b.pptx", "--json"]);
        assert!(matches!(cli.command, Command::Extract { files, text_only, json }
            if files == [PathBuf::from("a.docx"), PathBuf::from("b.pptx")] && !text_only && json));
        let cli = parse(&["kiku-cli", "extract", "a.txt"]);
        assert!(matches!(cli.command, Command::Extract { text_only, json, .. } if !text_only && !json));
    }

    #[test]
    fn rejects_an_unknown_mode() {
        let text =
            match Cli::try_parse_from(["kiku-cli", "transcribe", "a.wav", "--mode", "whisper"]) {
                Err(err) => err.to_string(),
                Ok(_) => panic!("unknown mode was accepted"),
            };
        assert!(text.contains("local") && text.contains("api"), "{text}");
    }
}
