// Theme and language live in the account menu, which the settings search can only reach by asking for it.
const EVENT = "neodysk:account-menu";
let wanted = false;

export function openAccountMenu() {
  wanted = true;
  window.dispatchEvent(new Event(EVENT));
}

/** Calls `open` when the account menu is asked for, also when it is only shown afterwards. */
export function onAccountMenu(open: () => boolean): () => void {
  const listener = () => {
    if (wanted && open()) wanted = false;
  };
  listener();
  window.addEventListener(EVENT, listener);
  return () => window.removeEventListener(EVENT, listener);
}
