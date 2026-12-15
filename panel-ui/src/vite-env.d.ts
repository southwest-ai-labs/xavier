/// <reference types="vite/client" />

interface ImportMetaEnv {
  readonly VITE_XAVIER_API_URL?: string;
  readonly VITE_XAVIER_CLOUD_URL?: string;
  readonly VITE_GOOGLE_OAUTH_CLIENT_ID?: string;
  readonly VITE_TURNSTILE_SITE_KEY?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
