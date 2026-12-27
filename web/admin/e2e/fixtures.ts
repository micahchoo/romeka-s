/**
 * The fixtures every spec starts from.
 *
 * `baseURL` comes from the record `globalSetup` wrote, so a spec navigates with
 * `page.goto('/#/items')` and reaches the ephemeral port the run bound.
 * `diagnostics` collects what the browser reported while the spec drove the app,
 * which is what the page-load spec asserts on.
 */
import { writeFileSync } from 'node:fs';

import { expect, test as base } from '@playwright/test';
import type { ConsoleMessage, Frame, Request, Response } from '@playwright/test';

import { readHarness } from './harness/state';

/** How long the network has to stay quiet before a step counts as finished. */
const QUIET_MS = 300;
const POLL_MS = 50;
const IDLE_TIMEOUT_MS = 5_000;

/**
 * The session probe's URL, `GET /api/me`.
 *
 * An anonymous caller gets 401 there by contract, and a browser logs every 4xx
 * response as a console error, so the probe's own answer is neither a failed
 * request nor a page error. Chromium locates that console message at the request
 * URL, so this names it without hiding anything a script logged. Every other
 * status on this route, and every status on any other route, still counts.
 */
const isSessionProbe = (url: string): boolean => {
  try {
    return new URL(url).pathname === '/api/me';
  } catch {
    return false;
  }
};

const isSessionProbeAnswer = (response: Response): boolean =>
  response.status() === 401 &&
  response.request().method() === 'GET' &&
  isSessionProbe(response.url());

/**
 * A player's load that Chromium dropped.
 *
 * React can build the media page's player, throw that render away and build it
 * again. The first player has asked for the file by then, and Chromium drops
 * its request. That is no failure when the player on the page got the whole
 * file, so such a request counts only when no other request for it finished.
 */
const isDroppedMediaLoad = (request: Request): boolean =>
  request.resourceType() === 'media' && request.failure()?.errorText === 'net::ERR_ABORTED';

export interface Diagnostics {
  /** Console errors since the last reset. */
  readonly consoleErrors: string[];
  /** Failed requests and responses at or above 400 since the last reset. */
  readonly failedRequests: string[];
  /** Forget what happened so far, so the next step is attributed on its own. */
  readonly reset: () => void;
  /** Wait until the page has no request in flight, so a late failure is seen. */
  readonly idle: () => Promise<void>;
}

interface Fixtures {
  readonly baseURL: string;
  readonly diagnostics: Diagnostics;
}

export const test = base.extend<Fixtures>({
  baseURL: async ({}, use) => {
    await use(readHarness().baseUrl);
  },
  // A screenshot shows that a part is missing, not that the browser lost its file.
  page: async ({ page }, use, testInfo) => {
    const lost: string[] = [];
    page.on('requestfailed', (request) => {
      lost.push(`${request.failure()?.errorText ?? 'failed'} ${request.method()} ${request.url()}`);
    });
    page.on('response', (response) => {
      if (response.status() >= 400) {
        lost.push(`${String(response.status())} ${response.request().method()} ${response.url()}`);
      }
    });
    await use(page);
    if (testInfo.status !== testInfo.expectedStatus) {
      writeFileSync(testInfo.outputPath('failed-requests.txt'), `${lost.join('\n')}\n`);
    }
  },
  diagnostics: async ({ page }, use) => {
    const consoleErrors: string[] = [];
    const failedRequests: string[] = [];
    const pending = new Map<Request, string>();
    const droppedMedia: Request[] = [];
    const answeredMedia = new Set<Request>();
    const loadedMedia = new Set<string>();
    let lastChange = Date.now();
    // The request for a new document, from when it is sent until that document
    // takes over the page.
    let navigation: Request | null = null;
    const onConsole = (message: ConsoleMessage): void => {
      if (message.type() === 'error' && !isSessionProbe(message.location().url)) {
        consoleErrors.push(message.text());
      }
    };
    const onRequest = (request: Request): void => {
      pending.set(request, request.url());
      if (request.isNavigationRequest() && request.frame() === page.mainFrame()) {
        navigation = request;
      }
      lastChange = Date.now();
    };
    const onRequestDone = (request: Request): void => {
      pending.delete(request);
      lastChange = Date.now();
    };
    const onRequestFinished = (request: Request): void => {
      if (answeredMedia.has(request)) {
        loadedMedia.add(request.url());
      }
    };
    const recordFailure = (request: Request): void => {
      failedRequests.push(
        `${request.method()} ${request.url()} ${request.failure()?.errorText ?? 'failed'}`,
      );
    };
    const onRequestFailed = (request: Request): void => {
      if (request === navigation) {
        navigation = null;
      }
      if (isDroppedMediaLoad(request)) {
        droppedMedia.push(request);
        return;
      }
      recordFailure(request);
    };
    // Judged once the page is quiet: the load that replaces a dropped one ends after it.
    const judgeDroppedMedia = (): void => {
      for (const request of droppedMedia.splice(0)) {
        if (!loadedMedia.has(request.url())) {
          recordFailure(request);
        }
      }
    };
    // The old page goes on asking until the new document takes over: an image it
    // starts in that gap is answered, and the browser never reports it finished.
    // So the old page's requests are dropped here, not when the navigation starts.
    // A move within the page also fires this, and drops nothing.
    const onFrameNavigated = (frame: Frame): void => {
      if (frame !== page.mainFrame() || navigation === null) {
        return;
      }
      for (const request of pending.keys()) {
        if (request !== navigation) {
          pending.delete(request);
        }
      }
      // A load by the old page's player says nothing about the new page's.
      judgeDroppedMedia();
      loadedMedia.clear();
      navigation = null;
      lastChange = Date.now();
    };
    const onResponse = (response: Response): void => {
      if (response.request().resourceType() === 'media' && [200, 206].includes(response.status())) {
        answeredMedia.add(response.request());
      }
      if (response.status() >= 400 && !isSessionProbeAnswer(response)) {
        failedRequests.push(`${String(response.status())} ${response.url()}`);
      }
    };
    page.on('console', onConsole);
    page.on('request', onRequest);
    page.on('requestfinished', onRequestDone);
    page.on('requestfinished', onRequestFinished);
    page.on('requestfailed', onRequestDone);
    page.on('requestfailed', onRequestFailed);
    page.on('response', onResponse);
    page.on('framenavigated', onFrameNavigated);
    await use({
      consoleErrors,
      failedRequests,
      // A request the previous page left behind belongs to that page: the browser
      // may never report it finished once the page is gone, so the next step
      // starts with no pending request.
      reset: () => {
        consoleErrors.length = 0;
        failedRequests.length = 0;
        pending.clear();
        droppedMedia.length = 0;
        loadedMedia.clear();
        lastChange = Date.now();
      },
      idle: async () => {
        const deadline = Date.now() + IDLE_TIMEOUT_MS;
        while (Date.now() < deadline) {
          if (pending.size === 0 && Date.now() - lastChange >= QUIET_MS) {
            judgeDroppedMedia();
            return;
          }
          await new Promise<void>((done) => {
            setTimeout(done, POLL_MS);
          });
        }
        judgeDroppedMedia();
        // A request still in flight is not a failure the browser reported, so
        // name it here rather than letting the step pass as clean.
        for (const url of pending.values()) {
          failedRequests.push(`still in flight after ${String(IDLE_TIMEOUT_MS)}ms: ${url}`);
        }
      },
    });
  },
});

/**
 * Assert the browser reported nothing for the step just taken. `label` names the
 * step in the failure, so a broken page is named by the entry that broke it.
 */
export const expectClean = async (diagnostics: Diagnostics, label: string): Promise<void> => {
  await diagnostics.idle();
  expect(diagnostics.consoleErrors, `${label}: console errors`).toEqual([]);
  expect(diagnostics.failedRequests, `${label}: failed requests`).toEqual([]);
};

export { expect };
