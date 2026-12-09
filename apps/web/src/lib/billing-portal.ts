export type PortalResponse = {
  data?: { portal_url?: string };
  error?: { message?: string };
};

export type PortalTab = {
  location: { href: string };
  close: () => void;
};

export const PORTAL_OPEN_FAILED =
  "Couldn't open the billing portal. Please try again or contact support.";

/**
 * The caller opens `tab` before the first await: browsers block window.open after
 * an await. A null tab means the popup was blocked, so the current tab navigates.
 * Returns the message to show, or null when the portal opened.
 */
export async function openBillingPortal(
  fetchPortal: () => Promise<PortalResponse>,
  tab: PortalTab | null,
  navigateCurrentTab: (url: string) => void
): Promise<string | null> {
  try {
    const response = await fetchPortal();
    const url = response.data?.portal_url;
    if (!url) {
      tab?.close();
      return response.error?.message || PORTAL_OPEN_FAILED;
    }
    if (tab) {
      tab.location.href = url;
    } else {
      navigateCurrentTab(url);
    }
    return null;
  } catch {
    tab?.close();
    return PORTAL_OPEN_FAILED;
  }
}
