process.stdin.resume();
process.stdin.on("data", () => {});
// 永不输出、永不退出：宿主必须在超时后杀掉本进程。
setInterval(() => {}, 1000);
