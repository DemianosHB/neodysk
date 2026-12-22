import { useEffect } from "react";
import { useLocation } from "react-router";

const CONTROL = "input, textarea, [role=combobox], [role=switch], [role=slider], [role=radio][aria-checked=true], button";
const WAIT_MS = 5000;
const HIGHLIGHT_MS = 2000;

/**
 * Brings `/settings/<category>#<field id>` to the field: scrolls to it, focuses its control and marks its row briefly.
 * The field may render late, after its data loads or its "Advanced settings" section opens, so it is waited for.
 */
export function useSettingTarget(ready: boolean) {
  const { hash, key, pathname } = useLocation();
  useEffect(() => {
    const id = hash.slice(1);
    if (!ready || !id) return;
    let row: Element | undefined;
    const reveal = () => {
      const el = document.getElementById(id);
      if (!el) return false;
      const control = el.matches(CONTROL) ? el : (el.querySelector<HTMLElement>(CONTROL) ?? el);
      row = el.closest(".divide-y > *") ?? el.parentElement ?? el;
      row.setAttribute("data-highlight", "");
      control.scrollIntoView({ block: "center" });
      control.focus({ preventScroll: true });
      // A locked (disabled) control cannot take the focus, so its row does.
      if (document.activeElement !== control) {
        row.setAttribute("tabindex", "-1");
        (row as HTMLElement).focus({ preventScroll: true });
      }
      return true;
    };
    const observer = new MutationObserver(() => {
      if (reveal()) observer.disconnect();
    });
    if (!reveal()) observer.observe(document.body, { childList: true, subtree: true });
    const giveUp = window.setTimeout(() => observer.disconnect(), WAIT_MS);
    const unmark = window.setTimeout(() => row?.removeAttribute("data-highlight"), HIGHLIGHT_MS);
    return () => {
      observer.disconnect();
      window.clearTimeout(giveUp);
      window.clearTimeout(unmark);
      row?.removeAttribute("data-highlight");
    };
  }, [ready, hash, key, pathname]);
}
