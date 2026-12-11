import { strings } from "./strings";
import { extra } from "./strings.extra";

export type Lang = "zh-CN" | "en-US" | "ja-JP";

class Locale {
  lang = $state<Lang>("zh-CN");
}

export const locale = new Locale();

export function setLang(value: string | undefined | null) {
  locale.lang = value === "en-US" || value === "ja-JP" ? value : "zh-CN";
  document.documentElement.lang = locale.lang;
}

/** Looks a key up (Rust-only table first, then the WPF table, then Chinese) and fills {0}, {1}…
 *  Reading `locale.lang` here makes every caller re-render when the UI language changes. */
export function t(key: string, ...args: Array<string | number>): string {
  const lang = locale.lang;
  const text =
    (extra[lang] as Record<string, string>)[key] ??
    (strings[lang] as Record<string, string>)[key] ??
    (strings["zh-CN"] as Record<string, string>)[key] ??
    key;
  return args.length ? text.replace(/\{(\d+)\}/g, (_, i) => String(args[Number(i)] ?? "")) : text;
}

export function langName(code: string | undefined | null): string {
  return code ? t("Lang." + code) : "—";
}
