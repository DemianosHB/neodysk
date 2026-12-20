import { useEffect } from "react";
import { useLocation } from "react-router";

/** How long the page may still grow above the target (sections load one by one) before it stays where it is. */
const SETTLE_MS = 4_000;

/**
 * Makes `/path#id` work in this single-page app: scrolls to the element with that id and focuses it
 * (give it `tabIndex={-1}` and a `scroll-mt-*`), on a direct load and on every navigation to the
 * link, also one that only changes the hash. Content above the target loads after the first
 * scroll and pushes it down, so the scroll repeats while the page grows, until the user scrolls,
 * touches or types.
 */
export function useHashTarget(id: string) {
  const { hash, key } = useLocation();
  useEffect(() => {
    if (hash !== `#${id}`) return;
    let focused = false;
    const align = () => {
      const el = document.getElementById(id);
      if (!el) return;
      el.scrollIntoView({ block: "start" });
      if (!focused) {
        el.focus({ preventScroll: true });
        focused = true;
      }
    };
    align();
    const stop = () => done();
    const events = ["wheel", "touchstart", "pointerdown", "keydown"] as const;
    const observer = new ResizeObserver(align);
    observer.observe(document.body);
    const timer = window.setTimeout(stop, SETTLE_MS);
    function done() {
      observer.disconnect();
      window.clearTimeout(timer);
      for (const e of events) window.removeEventListener(e, stop);
    }
    for (const e of events) window.addEventListener(e, stop, { passive: true });
    return done;
  }, [hash, key, id]);
}
