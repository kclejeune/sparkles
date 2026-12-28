// Global reactive state for the `?` Keyboard Shortcuts help dialog and `G` chord indicator.

class ShortcutsSheetState {
  open = $state(false);
  pendingChord = $state<'G' | null>(null);
  #returnTo: HTMLElement | null = null;

  show(opener?: HTMLElement | null) {
    if (opener !== undefined) {
      this.#returnTo = opener;
    } else if (typeof document !== 'undefined' && document.activeElement instanceof HTMLElement) {
      this.#returnTo = document.activeElement;
    }
    this.open = true;
  }

  close() {
    this.open = false;
  }

  toggle(opener?: HTMLElement | null) {
    if (this.open) this.close();
    else this.show(opener);
  }

  /** Consume and return the element that should regain focus when the dialog closes. */
  takeReturnTarget(): HTMLElement | null {
    const el = this.#returnTo;
    this.#returnTo = null;
    return el?.isConnected ? el : null;
  }
}

export const shortcutsSheet = new ShortcutsSheetState();
