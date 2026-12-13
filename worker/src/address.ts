/** The address in a From header, or null if there isn't exactly one. */
export function address(from: string): string | null {
  // Commas separate senders, except inside a quoted name.
  const unquoted = from.replace(/"(?:\\.|[^"\\])*"/g, "").trim();
  const match = /^[^<>,]*<([^<>\s,]+)>$/.exec(unquoted) ?? /^([^<>\s,]+)$/.exec(unquoted);
  return match ? match[1].toLowerCase() : null;
}
