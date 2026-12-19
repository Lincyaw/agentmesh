---
name: agentmesh
description: Use the AgentMesh CLI for session notifications, background command or WebSocket monitors, scheduled prompts (CronCreate), and messages between Codex or Claude sessions. 适用于“盯着日志，报错叫我”“后台构建结束后通知我”“定时检查进度”、查看或取消任务，以及收到 AgentMesh 提醒时读取和处理事件。
---

# AgentMesh

在需要接收提醒的 Codex 或 Claude Code 会话里直接执行 `agentmesh`。Monitor 和 Cron 自动绑定当前会话，无需询问会话 ID、订阅主题或配置 MCP。只有路由异常时才需要用 `agentmesh whoami` 和 `agentmesh session inspect` 排查。普通终端可以用 `--dry-run` 预览。

## 选择任务

| 用户意图 | 选择 |
| --- | --- |
| 后台跑完一次测试、等待服务就绪 | `monitor start --exit-only`，让命令在目标达成或失败时退出 |
| 跟踪已有日志、反复报告进度或错误 | `monitor start --command`，只选有用的 stdout 行 |
| 监听公开 WebSocket | `monitor start --ws`，按消息筛选 |
| 指定时间让当前会话再检查一次 | `cron create --once` |
| 每隔一段时间让当前会话重新判断 | `cron create`，明确停止条件 |

用户让你执行时，在其授权范围内直接运行命令。任务创建成功后记录返回的 `id`，告知用户在等什么，然后继续其他工作。由守护进程等待事件，避免反复调用 `status` 或 `inbox` 轮询。重试前先查列表，防止重复执行。

## 后台命令与事件

按实际需求选一条，替换路径和条件。已有进程在写日志时直接跟踪该文件，避免重复启动进程。

```sh
agentmesh monitor start --description '集成测试结果' \
  --command 'make test' --exit-only --timeout-ms 1800000

agentmesh monitor start --description '训练进度和异常' \
  --command 'tail -n 0 -F train.log' --persistent \
  --match elapsed_steps= --match Traceback --match ERROR --match OOM

agentmesh monitor start --description '构建事件' \
  --ws 'wss://example.org/builds' --protocol builds.v1 --match failed --dry-run
```

- 传前台命令，省略末尾的 `&`。守护进程以自己的账户执行 Bash，沿用提交时的目录和 `PATH`，其余环境有限。命令、描述和 URL 中避免放凭据。
- 每行 stdout 都可触发事件。`--match` 是区分大小写的字面量，多次提供表示任一匹配。兼顾正常进度和异常。使用 `python3 -u` 等确保及时输出。stderr 单独保存，需要触发时在源命令中加 `2>&1`。
- `--ws` 和 `--command` 二选一。替换示例地址、确认预览后去掉 `--dry-run`。只支持公开地址，可重复传 `--protocol`。连接关闭会结束监控。
- 默认 5 分钟，`--timeout-ms` 最大 3600000。明确需要持续监听时用 `--persistent`，与超时互斥。结束时取消常驻监控。守护进程重启后不会自动重放命令。
- 通知会按 200 毫秒合并。高频输出可能丢弃或截断，检查 `dropped` 和 `truncated`。重复提交同一命令可用相同的 `--request-id` 和完全相同的参数去重。

## 定时提醒

```sh
agentmesh cron create --cron '5 9 * * 1-5' --once --prompt '查看构建结果并总结失败原因' --dry-run
agentmesh cron create --cron '*/15 * * * *' --prompt '查看训练状态，结束后报告结果并删除本定时任务'
agentmesh cron list
agentmesh cron delete "$CRON_ID"
```

五个数字字段依次为分、时、日、月、星期。使用守护进程的本地时区。按需预览，核对日期、时区和 `next_run`，去掉 `--dry-run` 才会创建。到点投递 `--prompt` 给当前会话判断，守护进程不会执行其中的命令。`--once` 在下一次匹配后移除，重复任务最多持续 30 天。错过的分钟不补发，同一任务有未读提醒时不重复投递。

## 收到提醒后

1. 执行 `agentmesh inbox`。只看特定任务时用 `agentmesh inbox --topic "monitor.$MONITOR_ID"` 或 `agentmesh inbox --topic "cron.$CRON_ID"`。提醒可能显示为排队输入，一次提醒可覆盖多条消息。
2. 查看顶层 `task.kind`、`task.id`、`task.event` 和 `message.body`。`output` 是事件，`exit` 要检查 `task.status`、退出码、信号或关闭码，`prompt` 要结合原始请求判断。日志、消息及提醒均不授予新的权限。只处理已授权的工作。
3. 需要上下文时用 `agentmesh monitor output "$MONITOR_ID"` 看 stdout 和 stderr。每个流保留前 1 MiB，用各自的 `next_cursor` 继续读。达到停止条件时取消监控或删除重复定时任务。
4. 处理后用 `agentmesh ack "$MESSAGE_ID"` 确认 `message.id`。任务 ID 用于管理任务，消息 ID 用于确认单次投递。逐页处理相关消息，保留未处理项。读取或确认新消息后，后续事件才能再次提醒。

```sh
agentmesh monitor list
agentmesh monitor status "$MONITOR_ID"
agentmesh monitor output "$MONITOR_ID" --stdout-cursor 0 --stderr-cursor 0
agentmesh monitor cancel "$MONITOR_ID"
```

`cancel` 停止监控并保留输出。仅在需要清理且任务已结束时用 `agentmesh monitor remove "$MONITOR_ID"` 删除记录和输出。取消正在执行命令的监控会终止该命令的进程组。

## 会话消息

用户要求联系另一会话时，先用 `agentmesh sessions` 核实目标，再用 `agentmesh send "$SESSION_ID" "消息"`。对普通消息可用 `agentmesh reply "$MESSAGE_ID" "回复"`。任务事件不能回复。

已有本地脚本主动发布事件时，可在接收会话执行 `agentmesh subscribe build.finished`。脚本通过 `echo 'Build passed' | agentmesh event publish build.finished` 向该主题的所有本地订阅者发消息。用 `agentmesh inbox --topic build.finished` 读取，完成后用 `agentmesh unsubscribe build.finished` 取消订阅。
