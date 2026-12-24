const $ = id => document.getElementById(id);
const MiB = 1024 * 1024;
const limit = 128 * MiB;
const chunk = 16 * 1024;
const receiver = !!location.hash;
const stop = new AbortController();
const parts = [];
let pc, channel, file, deadline, disconnect;
let stage = "idle";
let bytes = 0;

function status(title, hint) {
  $("status").textContent = title;
  $("hint").textContent = hint;
}

function size(n) {
  return n < 1024 ? `${n} B` : n < MiB ? `${(n / 1024).toFixed(1)} KiB` : `${(n / MiB).toFixed(1)} MiB`;
}

function describe() {
  $("name").textContent = file.name;
  $("size").textContent = size(file.size);
  $("details").hidden = false;
}

function progress() {
  const percent = file.size ? Math.floor(bytes * 100 / file.size) : 100;
  $("progress").value = percent;
  $("amount").textContent = `${percent}% · ${size(bytes)} / ${size(file.size)}`;
  $("transfer").hidden = false;
}

function finish(title, hint) {
  if (stage === "done") return;
  stage = "done";
  clearTimeout(deadline);
  clearTimeout(disconnect);
  stop.abort();
  parts.length = 0;
  status(title, hint);
  for (const id of ["pick", "invite", "cancel", "accept"]) $(id).hidden = true;
  $("restart").hidden = false;
  // Allow the ordered channel to flush the final acknowledgement or cancellation.
  if (channel?.readyState === "open") {
    channel.close();
    setTimeout(() => pc.close(), 2000);
  } else {
    pc?.close();
  }
}

function fail(hint) {
  if (stage === "done") return;
  $("status").className = "error";
  finish("直传失败", hint);
}

async function publish(path, type) {
  await pc.setLocalDescription(type === "offer" ? await pc.createOffer() : await pc.createAnswer());
  // No trickle ICE: each slot holds exactly one complete description.
  if (pc.iceGatheringState !== "complete") {
    await new Promise((resolve, reject) => {
      stop.signal.addEventListener("abort", reject, { once: true });
      pc.onicegatheringstatechange = () => {
        if (pc.iceGatheringState === "complete") resolve();
      };
    });
  }
  const body = JSON.stringify(pc.localDescription);
  if (new Blob([body]).size > 65536) throw new Error("连接信息超过 64 KiB 限制。");
  const response = await fetch(path + type, {
    method: "PUT", headers: { "Content-Type": "application/json" }, body, signal: stop.signal,
  });
  if (response.status === 409) throw new Error("链接已被使用，请重新生成。");
  if (response.status !== 201) throw new Error("无法发布连接信息，请检查分享服务。");
}

async function poll(path, type) {
  while (!stop.signal.aborted) {
    const response = await fetch(path + type, { cache: "no-store", signal: stop.signal });
    if (response.ok) {
      const description = await response.json();
      if (description.type !== type) throw new Error("连接信息无效。");
      return pc.setRemoteDescription(description);
    }
    if (response.status !== 404) throw new Error("无法读取连接信息，请检查分享服务。");
    await new Promise(resolve => setTimeout(resolve, 1000));
  }
  throw stop.signal.reason;
}

async function connect() {
  stage = "connecting";
  $("pick").hidden = true;
  $("cancel").hidden = false;
  status(receiver ? "正在连接发送方" : "正在生成链接", "请确认两台设备在同一局域网内。");
  deadline = setTimeout(() => fail("连接超时，请重新生成链接并检查局域网是否允许设备互访。"), 300000);
  try {
    const id = receiver ? location.hash.slice(1) :
      Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, "0")).join("");
    if (!/^[0-9a-f]{32}$/.test(id)) return fail("接收链接不完整，请向发送方索取新链接。");
    const path = `/api/signal/${id}/`;
    pc = new RTCPeerConnection({ iceServers: [] });
    pc.onconnectionstatechange = () => {
      clearTimeout(disconnect);
      if (pc.connectionState === "failed") fail("无法直连，请检查网络和设备间的访问权限。");
      if (pc.connectionState === "disconnected") {
        disconnect = setTimeout(() => fail("设备已断开连接。"), 10000);
      }
    };
    if (receiver) {
      pc.ondatachannel = event => {
        if (channel || !event.channel.ordered || event.channel.label !== "file") return event.channel.close();
        bind(event.channel);
      };
      await poll(path, "offer");
      await publish(path, "answer");
    } else {
      bind(pc.createDataChannel("file", { ordered: true }));
      await publish(path, "offer");
      if (stop.signal.aborted) return;
      $("url").value = `${location.origin}/direct#${id}`;
      $("invite").hidden = false;
      status("等待接收方打开链接", "请仅将链接发给可信的接收方。");
      await poll(path, "answer");
      if (stage === "connecting") {
        $("invite").hidden = true;
        status("正在建立直连", "请保持两端页面打开。");
      }
    }
  } catch (error) {
    fail(error instanceof Error && error.name === "Error" ? error.message : "无法建立连接，请检查网络或重新生成链接。");
  }
}

function bind(dc) {
  channel = dc;
  dc.binaryType = "arraybuffer";
  dc.onclose = () => fail("对方已离开，传输中断。");
  dc.onerror = () => fail("直连通道出现错误。");
  dc.onopen = () => {
    clearTimeout(deadline);
    if (receiver) return;
    stage = "waiting";
    $("invite").hidden = true;
    status("等待对方确认", "对方同意接收后才会发送文件。");
    dc.send(JSON.stringify({ name: file.name, size: file.size }));
  };
  dc.onmessage = event => {
    try {
      receive(event.data);
    } catch {
      fail("无法处理收到的数据，请检查文件大小和可用内存。");
    }
  };
}

function receive(data) {
  if (stage === "done") return;
  if (data === "cancel") return finish("对方已取消", "传输已结束。");
  if (receiver && stage === "connecting" && typeof data === "string" && data.length <= 4096) {
    const meta = JSON.parse(data);
    if (typeof meta.name !== "string" || !meta.name || !Number.isSafeInteger(meta.size) ||
        meta.size < 0 || meta.size > limit) return fail("文件信息无效或超过 128 MiB 限制。");
    file = { name: meta.name.replace(/[/\\\x00-\x1f\u202a-\u202e\u2066-\u2069]/g, "_"), size: meta.size };
    stage = "consent";
    describe();
    status("收到文件请求", "请确认文件来自可信的发送方。");
    $("accept").hidden = false;
    $("cancel").textContent = "拒绝";
  } else if (stage === "waiting" && data === "accept") {
    sendFile().catch(() => fail("文件读取或发送失败，请检查原文件和网络。"));
  } else if (stage === "receiving" && data instanceof ArrayBuffer &&
             bytes < file.size && data.byteLength === Math.min(chunk, file.size - bytes)) {
    parts.push(data);
    bytes += data.byteLength;
    progress();
  } else if (stage === "receiving" && data === "end" && bytes === file.size) {
    const blob = new Blob(parts, { type: "application/octet-stream" });
    $("save").href = URL.createObjectURL(blob);
    $("save").download = file.name;
    $("save").hidden = false;
    channel.send("ok");
    finish("接收完成", "请在离开页面前保存文件。");
  } else if (stage === "confirming" && data === "ok") {
    finish("发送完成", "对方浏览器已收到完整文件。");
  } else {
    fail("收到意外的数据，传输已停止。");
  }
}

async function sendFile() {
  stage = "sending";
  status("正在发送", "请保持页面打开。");
  progress();
  while (bytes < file.size) {
    while (channel.bufferedAmount > MiB && stage === "sending") {
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    if (stage !== "sending") return;
    const data = await file.slice(bytes, bytes + chunk).arrayBuffer();
    if (stage !== "sending") return;
    if (!data.byteLength) return fail("原文件读取失败。");
    channel.send(data);
    bytes += data.byteLength;
    progress();
  }
  stage = "confirming";
  channel.send("end");
  status("等待接收确认", "正在确认对方已收到完整文件。");
}

$("pick").onclick = () => $("file").click();
$("file").onchange = () => {
  file = $("file").files[0];
  if (!file) return;
  if (file.size > limit) return status("文件过大", "请选择不超过 128 MiB 的文件。");
  describe();
  connect();
};
$("copy").onclick = async () => {
  $("url").select();
  try {
    if (navigator.clipboard) await navigator.clipboard.writeText($("url").value);
    else if (!document.execCommand("copy")) throw new Error();
    $("copy").textContent = "已复制";
  } catch {
    $("hint").textContent = "请手动复制下方链接。";
  }
};
$("accept").onclick = () => {
  stage = "receiving";
  $("accept").hidden = true;
  $("cancel").textContent = "取消";
  status("正在接收", "请保持页面打开。");
  progress();
  channel.send("accept");
};
$("cancel").onclick = () => {
  if (channel?.readyState === "open") channel.send("cancel");
  finish("已取消", "本次直传已结束。");
};

window.onhashchange = () => location.reload();
if (!window.RTCPeerConnection) fail("当前浏览器不支持 WebRTC，请更换浏览器。");
else if (receiver) connect();
else $("pick").disabled = false;
