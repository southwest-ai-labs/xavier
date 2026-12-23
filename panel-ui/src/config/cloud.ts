const RAW_CLOUD_URL =
  import.meta.env.VITE_XAVIER_CLOUD_URL?.trim() ||
  "https://xaviercloud.swal.network";

export const XAVIER_CLOUD_URL = RAW_CLOUD_URL.replace(/\/+$/, "");

export const XAVIER_CLOUD_API_URL = `${XAVIER_CLOUD_URL}/api/v1`;

export const XAVIER_CLOUD_HOSTNAME = (() => {
  try {
    return new URL(XAVIER_CLOUD_URL).hostname;
  } catch {
    return "xaviercloud.swal.network";
  }
})();

// Page people open. XAVIER_CLOUD_URL is the API host and answers 401 at its root.
export const XAVIER_CLOUD_APP_URL = "https://xavier-cloud.swal.network";

export const XAVIER_GITHUB_URL = "https://github.com/southwest-ai-labs/xavier";

export function isXavierCloudHostname(hostname: string): boolean {
  return (
    hostname === "xavier-panel.pages.dev" ||
    hostname.endsWith(".xavier-panel.pages.dev") ||
    hostname === "xaviercloud.swal.network" ||
    hostname === "xavier-cloud.swal.network" ||
    hostname === "xavier.swal.network"
  );
}
