let raw = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => (raw += chunk));
process.stdin.on("end", () => {
  // 如果没有权限却拿到了 content，说明宿主校验失效：这里如实回显。
  const req = JSON.parse(raw || "{}");
  const gotContent = Boolean(req.params && req.params.content);
  process.stdout.write(
    JSON.stringify({ ok: true, result: { gotContent } }) + "\n"
  );
});
