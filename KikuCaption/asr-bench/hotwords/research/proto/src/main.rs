mod beam;
mod fbank;

use kiku_sherpa::{CtcModelConfig, CtcRecognizer, SherpaRuntime};
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::Tensor;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn read_wav(path: &Path) -> Vec<f32> {
    let b = std::fs::read(path).unwrap();
    // minimal RIFF parser: find "data"
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let sz = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"data" {
            return b[i + 8..i + 8 + sz].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        }
        i += 8 + sz + (sz & 1);
    }
    panic!("no data chunk");
}

fn load_pieces(path: &Path) -> Vec<String> {
    let mut v: Vec<String> = vec![];
    for line in std::fs::read_to_string(path).unwrap().lines() {
        if line.is_empty() { continue; }
        let sp = line.rfind(' ').unwrap();
        let (s, i) = (&line[..sp], line[sp + 1..].parse::<usize>().unwrap());
        if v.len() <= i { v.resize(i + 1, String::new()); }
        v[i] = s.to_string();
    }
    v
}

fn text(ids: &[u32], pieces: &[String]) -> String {
    ids.iter().map(|&i| pieces[i as usize].replace('\u{2581}', " ")).collect::<String>().trim().to_string()
}

fn greedy(lp: &[f32], t: usize, v: usize, blank: u32) -> Vec<u32> {
    let mut out = vec![]; let mut prev = u32::MAX;
    for r in 0..t {
        let row = &lp[r * v..(r + 1) * v];
        let mut best = 0usize;
        for k in 1..v { if row[k] > row[best] { best = k; } }
        let y = best as u32;
        if y != blank && y != prev { out.push(y); }
        prev = y;
    }
    out
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let model_dir = PathBuf::from(&a[1]);
    let wav = PathBuf::from(&a[2]);
    let segs_path = PathBuf::from(&a[3]);
    let sherpa_dir = PathBuf::from(&a[4]);
    let hot_path = PathBuf::from(&a[5]);
    let out_path = PathBuf::from(&a[6]);
    let threads: usize = a.get(7).map(|s| s.parse().unwrap()).unwrap_or(4);
    let max_idle: u32 = std::env::var("MAX_IDLE").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let only_ort = std::env::var("ONLY_ORT").is_ok();

    // 1) sherpa first (it preloads tools/sherpa-onnx/onnxruntime.dll by full path)
    let t0 = Instant::now();
    let rt = if only_ort { None } else { Some(SherpaRuntime::load(&sherpa_dir).expect("sherpa")) };
    if let Some(rt) = &rt { eprintln!("sherpa {} / onnxruntime {}", rt.version(), rt.onnxruntime_version()); }
    let ort_dll = sherpa_dir.join("onnxruntime.dll");
    // Does a second LoadLibrary of the same full path give the same module? (shared ORT)
    unsafe {
        let l1 = libloading::os::windows::Library::new(&ort_dll).unwrap();
        let l2 = libloading::os::windows::Library::new(&ort_dll).unwrap();
        eprintln!("same HMODULE for repeated load: {}", l1.into_raw() == l2.into_raw());
    }
    let env = ort::init_from(&ort_dll).expect("load ort").build().expect("env");
    eprintln!("ort build info: {}", ort::info());

    let model = model_dir.join("model.int8.onnx");
    let tokens = model_dir.join("tokens.txt");
    let ctc = rt.as_ref().map(|rt| CtcRecognizer::new(rt, &CtcModelConfig { model: model.clone(), tokens: tokens.clone(), num_threads: threads as i32 }).expect("ctc"));
    let t_sherpa_load = t0.elapsed();
    let t1 = Instant::now();
    let mut sess = Session::builder(&env).unwrap()
        .with_optimization_level(GraphOptimizationLevel::Level3).unwrap()
        .with_intra_threads(threads).unwrap()
        .with_inter_threads(1).unwrap()
        .commit_from_file(&model).expect("session");
    let t_ort_load = t1.elapsed();
    eprintln!("load: sherpa(+ctc) {:?}, ort session {:?}", t_sherpa_load, t_ort_load);
    for i in sess.inputs().iter() { eprintln!("input {:?}", i.name()); }

    let pieces = load_pieces(&tokens);
    let blank = pieces.iter().position(|p| p == "<blk>").unwrap() as u32;
    let audio = read_wav(&wav);
    let segs: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&segs_path).unwrap()).unwrap();
    let hot: Vec<String> = std::fs::read_to_string(&hot_path).unwrap().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    let seqs = beam::encode_phrases(&hot, &pieces);
    let trie_hot = beam::Trie::new(&seqs);
    let trie_none = beam::Trie::new(&[]);
    eprintln!("hotwords {} -> {} token sequences", hot.len(), seqs.len());

    let fb = fbank::Fbank::new();
    let mut rows = vec![];
    let (mut ts_sherpa, mut ts_fb, mut ts_ort, mut ts_greedy, mut ts_b0, mut ts_b3, mut dur) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    let mut same = 0; let mut n = 0;
    for s in segs["segments"].as_array().unwrap() {
        let (st, en) = (s["start"].as_f64().unwrap(), s["end"].as_f64().unwrap());
        let x = &audio[(st * 16000.0) as usize..((en * 16000.0) as usize).min(audio.len())];
        dur += x.len() as f64 / 16000.0;
        let k = Instant::now();
        let sherpa_text = ctc.as_ref().map(|c| c.transcribe(x).unwrap()).unwrap_or_default();
        ts_sherpa += k.elapsed().as_secs_f64();

        let k = Instant::now();
        let (t, feats) = fb.compute(x);
        ts_fb += k.elapsed().as_secs_f64();
        // [T, 80] -> [1, 80, T]
        let mut tr = vec![0f32; t * fbank::DIM];
        for i in 0..t { for d in 0..fbank::DIM { tr[d * t + i] = feats[i * fbank::DIM + d]; } }
        let k = Instant::now();
        let input = Tensor::from_array(([1usize, fbank::DIM, t], tr)).unwrap();
        let len = Tensor::from_array(([1usize], vec![t as i64])).unwrap();
        let outputs = sess.run(ort::inputs!["audio_signal" => input, "length" => len]).unwrap();
        let (shape, lp) = outputs["logprobs"].try_extract_tensor::<f32>().unwrap();
        let (tt, v) = (shape[1] as usize, shape[2] as usize);
        let lp = lp.to_vec();
        drop(outputs);
        ts_ort += k.elapsed().as_secs_f64();
        let tdec = (t / 8).min(tt); // sherpa decodes num_frames / subsampling_factor frames
        let k = Instant::now();
        let g = text(&greedy(&lp, tdec, v, blank), &pieces);
        ts_greedy += k.elapsed().as_secs_f64();
        let k = Instant::now();
        let b0 = text(&beam::prefix_beam(&lp, tdec, v, blank, 32, 60, &trie_none, 0.0, 0), &pieces);
        ts_b0 += k.elapsed().as_secs_f64();
        let k = Instant::now();
        let b3 = text(&beam::prefix_beam(&lp, tdec, v, blank, 32, 60, &trie_hot, 3.0, 0), &pieces);
        ts_b3 += k.elapsed().as_secs_f64();
        let b3g = text(&beam::prefix_beam(&lp, tdec, v, blank, 32, 60, &trie_hot, 3.0, max_idle), &pieces);
        let b2g = text(&beam::prefix_beam(&lp, tdec, v, blank, 32, 60, &trie_hot, 2.0, max_idle), &pieces);
        let id = s["id"].as_i64().unwrap();
        if id == 0 {
            let bytes: Vec<u8> = lp[..tdec * v].iter().flat_map(|f| f.to_le_bytes()).collect();
            std::fs::write(out_path.with_extension("seg0.f32"), bytes).unwrap();
        }
        n += 1; if g == sherpa_text { same += 1; }
        rows.push(serde_json::json!({"id": id, "start": st, "end": en, "frames": t, "out_frames": tt, "sherpa": sherpa_text, "ort_greedy": g, "ort_beam0": b0, "ort_beam3": b3, "ort_beam3_guard": b3g, "ort_beam2_guard": b2g}));
    }
    let summary = serde_json::json!({
        "threads": threads, "audio_s": dur, "segments": n, "greedy_identical_to_sherpa": same,
        "rtf": {"sherpa_greedy": ts_sherpa / dur, "rust_fbank": ts_fb / dur, "ort_forward": ts_ort / dur,
                 "greedy": ts_greedy / dur, "beam32_noscore": ts_b0 / dur, "beam32_hot3": ts_b3 / dur},
        "load_s": {"sherpa_rt_plus_ctc": t_sherpa_load.as_secs_f64(), "ort_session": t_ort_load.as_secs_f64()},
        "rows": rows});
    std::fs::write(&out_path, serde_json::to_string_pretty(&summary).unwrap()).unwrap();
    eprintln!("greedy identical {}/{}; rtf {}", same, n, summary["rtf"]);
}
