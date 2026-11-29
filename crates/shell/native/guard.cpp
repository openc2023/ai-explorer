// 外壳扩展调用的异常护栏：第三方右键扩展可能抛出未处理的 C++ / SEH 异常，
// Rust 无法捕获外来异常（会直接中止进程）。这里用 /EHa + catch(...) 兜住，
// 把异常转成 E_UNEXPECTED 交回 Rust。只包 IContextMenu 的四个入口。
#include <windows.h>
#include <shobjidl.h>

#define GUARD(expr) try { return (expr); } catch (...) { return E_UNEXPECTED; }

extern "C" {
HRESULT aie_cm_query(IContextMenu* cm, HMENU m, UINT idx, UINT first, UINT last, UINT flags) {
    GUARD(cm->QueryContextMenu(m, idx, first, last, flags))
}
HRESULT aie_cm_invoke(IContextMenu* cm, CMINVOKECOMMANDINFO* info) {
    GUARD(cm->InvokeCommand(info))
}
HRESULT aie_cm_verb(IContextMenu* cm, UINT_PTR id, UINT type, LPSTR buf, UINT cch) {
    GUARD(cm->GetCommandString(id, type, nullptr, buf, cch))
}
HRESULT aie_cm3_msg(IContextMenu3* cm, UINT msg, WPARAM w, LPARAM l, LRESULT* r) {
    GUARD(cm->HandleMenuMsg2(msg, w, l, r))
}
HRESULT aie_cm2_msg(IContextMenu2* cm, UINT msg, WPARAM w, LPARAM l) {
    GUARD(cm->HandleMenuMsg(msg, w, l))
}
}
