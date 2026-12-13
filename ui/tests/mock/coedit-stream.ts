import { expect, type Page } from '@playwright/test';

export const snapshot = {
  contentType: 'text/event-stream',
  body: 'event: presence\ndata: {"action":"snapshot","editors":[]}\n\n',
};

// Playwright fulfills a response all at once. Keep an admitted stream open so
// tests control events independently of heartbeat intervals and reconnects.
export async function holdStreams(page: Page) {
  await page.addInitScript(() => {
    const fetch = window.fetch.bind(window);
    window.fetch = async (input, init) => {
      const response = await fetch(input, init);
      if (typeof input !== 'string' || !input.includes('/coedit/stream?') || !response.ok)
        return response;
      const id = new URL(input, location.origin).searchParams.get('sessionId');
      const initial = await response.arrayBuffer();
      const body = new ReadableStream({
        start(controller) {
          controller.enqueue(new Uint8Array(initial));
          // Deliberately allow delivery after abort to exercise obsolete callbacks.
          document.addEventListener('coedit-' + id, (event) => {
            controller.enqueue(new TextEncoder().encode((event as CustomEvent<string>).detail));
            event.preventDefault();
          });
        },
      });
      return new Response(body, { headers: response.headers });
    };
  });
}

export async function emit(page: Page, id: string, event: string, data: object) {
  const received = await page.evaluate(
    ([session, detail]) =>
      !document.dispatchEvent(new CustomEvent('coedit-' + session, { detail, cancelable: true })),
    [id, 'event: ' + event + '\ndata: ' + JSON.stringify(data) + '\n\n'],
  );
  expect(received).toBe(true);
}
