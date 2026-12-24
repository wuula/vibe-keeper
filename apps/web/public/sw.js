// Vibe Keeper phone page service worker (ADR0385, M10-T114). It only shows Web Push
// notifications; it never caches or intercepts requests, so pages keep their no-store behaviour.
self.addEventListener("push", (event) => {
  let data = {};
  try { data = event.data ? event.data.json() : {}; } catch { data = { body: event.data ? event.data.text() : "" }; }
  const title = typeof data.title === "string" && data.title ? data.title : "Vibe Keeper";
  const body = typeof data.body === "string" ? data.body : "";
  event.waitUntil(self.registration.showNotification(title, { body, icon: "/icons/icon-192.png", data: { url: "/remote" } }));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
    const open = windows.find((client) => new URL(client.url).pathname.startsWith("/remote"));
    if (open) return open.focus();
    return self.clients.openWindow("/remote");
  })());
});
