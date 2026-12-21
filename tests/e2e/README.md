# e2e：在 zellij 里跑一次 trzsz 传输

锁的是这条回归：filter 命中 trigger 时把已经发过的 256 字节历史又发了一遍，tssh 还往 pane 里打多行诊断 —— 在 zellij（它把 pane 输出送进自己的 VT 解析器再重绘）里表现为历史重复、行错位、状态栏要切 tab 才回来。Go 版没有这些问题，这个脚本断言这里也没有。

## 前置

- Windows + `zellij.exe`（0.46 已验）
- 远端装了 `trz` / `tsz`（trzsz-rs 或 go 均可）
- 本机 ssh 能免密连到目标主机
- `uv.exe`

## 跑

```powershell
$env:TRZSZ_E2E_HOST = "office"          # ssh 别名，必填
uv run --with pywinpty --with pyte --python 3.12 python tests/e2e/zellij_trzsz.py
```

退出码 0 = PASS。失败会打印 `FAIL:` 列表和当时的整屏快照。

## 变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `TRZSZ_E2E_HOST` | 必填 | ssh 别名 |
| `TRZSZ_E2E_TSSH` | `target/release/tssh.exe` | 被测二进制 |
| `TRZSZ_E2E_ZELLIJ` | `zellij`（PATH） | zellij 可执行文件 |
| `TRZSZ_E2E_REMOTE_TRZ` / `_TSZ` | `trz` / `tsz` | 远端工具，可用 `~/bin/trz` 这种路径 |
| `TRZSZ_E2E_KEEP` | 未设 | 设了就不关 session，并打印最后 4KB 字节流 |

## 断言

1. 屏幕上出现两条 `Saved ...`（上传 + 下载）
2. 服务端 `ls -l /tmp/<payload>` 可见
3. 下载完成后远端 shell 回到提示符（`E2E_DONE`）
4. 登录 banner 只出现一次
5. 没有 `cannot open the trzsz tunnel` / `cancelling the transfer`
6. 没有 `[tssh]` / `[trzsz]` 调试行（`TRZSZ_DEBUG=1` 开着也不许进 pane）
7. 末行仍是 zellij 状态栏
8. 下载文件落到 `TRZSZ_WRAPPER_DOWNLOAD_DIR`

传输本身不弹对话框：用 trzsz 自带的 `TRZSZ_WRAPPER_UPLOAD_FILES` / `TRZSZ_WRAPPER_DOWNLOAD_DIR` 钩子代替文件/目录选择器。

## 说明

`term.py` 是 pyte 的宽容包装：zellij 会向终端发 DSR/DA/kitty 查询，pyte 的原生 handler 不接受这些调用带的 `private=True` 关键字，不包一层解析会中断。

## 第二个脚本：选择器（对话框）

```powershell
$env:TRZSZ_E2E_HOST = "office"
uv run --with pywinpty --with pyte --python 3.12 python tests/e2e/zellij_trzsz_chooser.py
```

`TRZSZ_DIALOG_CMD` 代替原生对话框（ConPTY 里没有桌面）。两个用例：

- `picker-cancel`：选择器慢 3 秒后“取消”。断言：等待期间按键**仍到达远端**（`%TEMP%\tssh-trzsz.log` 里有 `-> ... DURING-PICKER`）、取消后自动回到提示符、**一次 Enter 只多一行提示符**、**一次 `ls` 就出现输出**。
- `picker-upload`：选择器返回一个本地路径。断言上传完成、远端文件大小正确、状态栏在位。

这两个用例锁的是“传输接管终端期间做阻塞交互”那类事故：对话框开着 → 服务端输出被吞、客户端按键被吃 → 看起来像卡死。
