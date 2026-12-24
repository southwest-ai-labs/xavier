/**
 * Reads a `.swalpack` file in the browser so the seller sees what they are about
 * to publish. The node validates the file again; this is only the preview.
 * Format: `crates/xavier-market/src/pack.rs`.
 */
const MAGIC = "SWALPACK1\n";

export interface PackPreview {
  records: PackRecord[];
  hex: string;
}

export interface PackRecord {
  text: string;
  /** Every other field of the record, so nothing that is sold stays hidden. */
  rest: string;
}

export function readRecords(jsonl: string): PackRecord[] {
  return jsonl
    .split("\n")
    .filter((line) => line.trim() !== "")
    .map((line) => {
      const record: unknown = JSON.parse(line);
      if (typeof record !== "object" || record === null || Array.isArray(record)) {
        return { text: JSON.stringify(record), rest: "" };
      }
      const { content, ...rest } = record as Record<string, unknown>;
      if (typeof content !== "string") return { text: JSON.stringify(record), rest: "" };
      return { text: content, rest: Object.keys(rest).length > 0 ? JSON.stringify(rest) : "" };
    });
}

export function readPack(bytes: Uint8Array): PackPreview {
  const text = new TextDecoder("utf-8", { fatal: true });
  if (bytes.length < MAGIC.length + 8 || text.decode(bytes.subarray(0, MAGIC.length)) !== MAGIC) {
    throw new Error("El archivo no es un paquete .swalpack.");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const start = MAGIC.length + 8;
  const manifestEnd = start + Number(view.getBigUint64(MAGIC.length));
  let records: PackRecord[];
  try {
    const manifest = JSON.parse(text.decode(bytes.subarray(start, manifestEnd))) as {
      entries: { name: string }[];
    };
    if (manifest.entries.length !== 1 || manifest.entries[0].name !== "memories.jsonl") throw new Error();
    records = readRecords(text.decode(bytes.subarray(manifestEnd)));
  } catch {
    throw new Error("No se puede leer el contenido del paquete. ¿Está dañado o ya cifrado?");
  }
  return { records, hex: Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("") };
}
