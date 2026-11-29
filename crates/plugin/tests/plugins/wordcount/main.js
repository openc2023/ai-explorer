let raw = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => (raw += chunk));
process.stdin.on("end", () => {
  try {
    const req = JSON.parse(raw);
    const text = (req.params && req.params.content) || "";
    const words = text.split(/\s+/).filter(Boolean).length;
    const lines = text ? text.split(/\r?\n/).length : 0;
    process.stdout.write(
      JSON.stringify({ ok: true, result: { words, lines, chars: text.length } }) + "\n"
    );
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, error: String(err) }) + "\n");
  }
});
