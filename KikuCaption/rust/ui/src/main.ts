import { mount } from "svelte";
import App from "./App.svelte";
import "./app.css";

// The WebView menu (Reload, Inspect) is not part of the app. Text fields keep it so copy/paste works.
function keepsNativeMenu(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  const field = target.closest("input, textarea");
  if (field instanceof HTMLTextAreaElement) return true;
  if (field instanceof HTMLInputElement) {
    const blocked = ["button", "checkbox", "radio", "range", "color", "file", "submit", "reset", "image", "hidden"];
    return !blocked.includes(field.type);
  }
  return false;
}

document.addEventListener(
  "contextmenu",
  (event) => {
    if (keepsNativeMenu(event.target)) return;
    event.preventDefault();
  },
  true,
);

if (import.meta.env.PROD) {
  window.addEventListener(
    "keydown",
    (event) => {
      const key = event.key.toLowerCase();
      const reload = key === "f5" || ((event.ctrlKey || event.metaKey) && key === "r");
      if (!reload) return;
      event.preventDefault();
      event.stopPropagation();
    },
    true,
  );
}

mount(App, { target: document.getElementById("app")! });
