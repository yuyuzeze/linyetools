/** Moves a floating layer onto `document.body` so an overflow:hidden ancestor cannot clip it. */
export function portal(node: HTMLElement): { destroy(): void } {
  document.body.appendChild(node);
  return {
    destroy() {
      node.remove();
    },
  };
}
