/**
 * The entire renderer-facing desktop surface.
 *
 * This script is injected as a Tauri initialization script (before any page
 * script runs) and defines `window.revisionDesktop` with exactly the four
 * members the existing web UI already uses:
 *
 *   runtime   "desktop"
 *   platform  "darwin" | "win32" | "linux"
 *   openFolder()            -> invokes the one desktop command
 *   onCommand(listener)     -> subscribes to the whitelisted menu commands
 *
 * There is deliberately no filesystem, shell, HTTP, dialog, clipboard, window
 * or session API here: the renderer cannot name a path, a URL, a command or a
 * process. The two placeholders are replaced at startup with the Rust-side
 * whitelist and platform so the list has a single source of truth.
 */
(function () {
  "use strict";

  var internals = window.__TAURI_INTERNALS__;
  if (!internals || typeof internals.invoke !== "function" || typeof internals.transformCallback !== "function") {
    return;
  }

  var COMMANDS = __REVISION_COMMANDS__;
  var PLATFORM = __REVISION_PLATFORM__;
  var EVENT = "revision:command";
  var allowed = Object.create(null);
  for (var index = 0; index < COMMANDS.length; index += 1) allowed[COMMANDS[index]] = true;

  var activeListeners = [];

  function unlisten(id) {
    try {
      var eventInternals = window.__TAURI_EVENT_PLUGIN_INTERNALS__;
      if (eventInternals && typeof eventInternals.unregisterListener === "function") {
        eventInternals.unregisterListener(EVENT, id);
      }
    } catch {
      /* listener slot already gone */
    }
    try {
      internals.invoke("plugin:event|unlisten", { event: EVENT, eventId: id });
    } catch {
      /* unlisten is best-effort on teardown */
    }
  }

  function onCommand(listener) {
    if (typeof listener !== "function") return function () {};
    var disposed = false;
    var stopId = null;

    function handler(event) {
      var value = event && event.payload;
      if (typeof value === "string" && allowed[value] === true) listener(value);
    }

    internals.invoke("plugin:event|listen", {
      event: EVENT,
      target: { kind: "Any" },
      handler: internals.transformCallback(handler)
    }).then(function (id) {
      if (disposed) {
        unlisten(id);
        return;
      }
      stopId = id;
    }, function () {
      /* no active app shell: commands simply never arrive */
    });

    function off() {
      if (disposed) return;
      disposed = true;
      var position = activeListeners.indexOf(off);
      if (position >= 0) activeListeners.splice(position, 1);
      if (stopId !== null) {
        var id = stopId;
        stopId = null;
        unlisten(id);
      }
    }

    activeListeners.push(off);
    return off;
  }

  var api = Object.freeze({
    runtime: "desktop",
    platform: PLATFORM,
    openFolder: function openFolder() {
      return Promise.resolve(internals.invoke("desktop_open_folder")).then(function () {});
    },
    onCommand: onCommand
  });

  Object.defineProperty(window, "revisionDesktop", {
    value: api,
    writable: false,
    enumerable: true,
    configurable: false
  });

  // The page already releases its listener on pagehide; this is the safety net
  // for a document that dies without running that callback.
  window.addEventListener("pagehide", function () {
    var listeners = activeListeners.slice();
    activeListeners.length = 0;
    for (var index = 0; index < listeners.length; index += 1) listeners[index]();
  }, { once: true });
})();
