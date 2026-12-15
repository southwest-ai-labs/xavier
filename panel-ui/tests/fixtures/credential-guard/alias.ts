function leakSecret() {
  return "value";
}
export { leakSecret as harmlessAlias };