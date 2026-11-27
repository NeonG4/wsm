/// <reference lib="webworker" />
// Service worker: offline app shell (precache) + push notifications.
import { cleanupOutdatedCaches, precacheAndRoute } from 'workbox-precaching';
import { clientsClaim } from 'workbox-core';

declare const self: ServiceWorkerGlobalScope & { __WB_MANIFEST: Array<{ url: string; revision: string | null }> };

precacheAndRoute(self.__WB_MANIFEST);
cleanupOutdatedCaches();
self.skipWaiting();
clientsClaim();

interface Payload {
  title: string;
  body: string;
  tag?: string;
  url?: string;
}

self.addEventListener('push', (event) => {
  let payload: Payload;
  if (!event.data) {
    // Payload-less pushes come only from the watchdog: the hub itself stopped checking in.
    payload = {
      title: 'Primary workstation unreachable',
      body: 'The hub stopped checking in. It may be off, asleep, or offline.',
      tag: 'hub-down',
      url: '#/',
    };
  } else {
    try {
      payload = event.data.json() as Payload;
    } catch {
      payload = { title: 'Workstation Manager', body: event.data.text() };
    }
  }
  event.waitUntil(
    self.registration.showNotification(payload.title, {
      body: payload.body,
      tag: payload.tag,
      data: { url: payload.url ?? '#/' },
      icon: '/pwa-192x192.png',
      badge: '/pwa-64x64.png',
    }),
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const hash = (event.notification.data?.url as string | undefined) ?? '#/';
  const target = new URL('/' + hash.replace(/^\/?/, ''), self.location.origin).href;
  event.waitUntil(
    (async () => {
      const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
      for (const client of windows) {
        if ('focus' in client) {
          await client.focus();
          if ('navigate' in client) await (client as WindowClient).navigate(target);
          return;
        }
      }
      await self.clients.openWindow(target);
    })(),
  );
});
