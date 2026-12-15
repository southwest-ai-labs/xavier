declare function loadToken(): string;
export function harmlessIndirect() {
  const captured = loadToken();
  return captured;
}