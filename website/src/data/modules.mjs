// What the site says about each built-in module. Which modules exist, and what each one needs, is read
// from rong_modules/src/lib.rs (src/lib/repo.mjs); the build fails when this list and that one differ,
// or when a name in `gives` is not in the module's document.

/** @typedef {{ en: string, zh: string }} Text */

/** @type {{ id: string, title: Text }[]} */
export const GROUPS = [
  { id: 'web', title: { en: 'The web’s own APIs', zh: 'Web 标准 API' } },
  { id: 'system', title: { en: 'Files, processes and time', zh: '文件、进程与时间' } },
  { id: 'data', title: { en: 'Data', zh: '数据' } },
];

/** @type {Record<string, { group: string, title: Text, gives: string[], does: Text }>} */
export const MODULES = {
  http: {
    group: 'web', title: { en: 'HTTP', zh: 'HTTP' },
    gives: ['fetch', 'Request', 'Response', 'Headers', 'FormData', 'Rong.SSE'],
    does: { en: 'Make requests and read server-sent events', zh: '发请求，读服务器推送事件' },
  },
  stream: {
    group: 'web', title: { en: 'Streams', zh: '流' },
    gives: ['ReadableStream', 'WritableStream', 'CompressionStream', 'DecompressionStream'],
    does: { en: 'Read and write data piece by piece', zh: '一段一段地读写数据' },
  },
  url: {
    group: 'web', title: { en: 'URL', zh: 'URL' },
    gives: ['URL', 'URLSearchParams'],
    does: { en: 'Take addresses apart and build them', zh: '拆解和拼接网址' },
  },
  abort: {
    group: 'web', title: { en: 'Abort', zh: '取消' },
    gives: ['AbortController', 'AbortSignal'],
    does: { en: 'Cancel work that is under way', zh: '取消正在进行的工作' },
  },
  event: {
    group: 'web', title: { en: 'Events', zh: '事件' },
    gives: ['EventTarget', 'Event', 'CustomEvent', 'EventEmitter'],
    does: { en: 'Send events and listen for them', zh: '派发和监听事件' },
  },
  worker: {
    group: 'web', title: { en: 'Worker', zh: 'Worker' },
    gives: ['Worker'],
    does: { en: 'Run a script on a thread of its own', zh: '让脚本在单独的线程上运行' },
  },
  encoding: {
    group: 'web', title: { en: 'Encoding', zh: '编码' },
    gives: ['TextEncoder', 'TextDecoder', 'btoa', 'atob'],
    does: { en: 'Turn text into bytes and Base64, and back', zh: '文本与字节、Base64 互转' },
  },
  buffer: {
    group: 'web', title: { en: 'Blob and File', zh: 'Blob 与 File' },
    gives: ['Blob', 'File'],
    does: { en: 'Hold binary data with its type and name', zh: '存放二进制数据及其类型和名称' },
  },
  crypto: {
    group: 'web', title: { en: 'Crypto', zh: '加密' },
    gives: ['crypto', 'crypto.subtle', 'CryptoKey'],
    does: { en: 'Hash, sign, encrypt and derive keys', zh: '摘要、签名、加密和派生密钥' },
  },
  timer: {
    group: 'web', title: { en: 'Timers', zh: '定时器' },
    gives: ['setTimeout', 'setInterval', 'queueMicrotask', 'Rong.sleep'],
    does: { en: 'Do something later, or again and again', zh: '稍后执行，或反复执行' },
  },
  console: {
    group: 'web', title: { en: 'Console', zh: '控制台' },
    gives: ['console'],
    does: { en: 'Print, inspect, count and time', zh: '打印、查看、计数和计时' },
  },
  exception: {
    group: 'web', title: { en: 'DOMException', zh: 'DOMException' },
    gives: ['DOMException'],
    does: { en: 'The error type the web’s APIs throw', zh: 'Web API 抛出的错误类型' },
  },
  fs: {
    group: 'system', title: { en: 'File system', zh: '文件系统' },
    gives: ['Rong.file', 'Rong.write', 'Rong.readDir'],
    does: { en: 'Read, write and list files', zh: '读写文件，列出目录' },
  },
  command: {
    group: 'system', title: { en: 'Commands', zh: '命令' },
    gives: ['Rong.spawn', 'Rong.$', 'Rong.env', 'Rong.args'],
    does: { en: 'Start other programs, read arguments and the environment', zh: '启动其他程序，读取参数和环境变量' },
  },
  cron: {
    group: 'system', title: { en: 'Cron', zh: 'Cron' },
    gives: ['Rong.cron', 'Rong.cron.parse'],
    does: { en: 'Run a function on a schedule, inside the process', zh: '在进程内按计划运行函数' },
  },
  assert: {
    group: 'system', title: { en: 'Assert', zh: '断言' },
    gives: ['assert'],
    does: { en: 'Stop when something is not as expected', zh: '结果不符合预期时停下来' },
  },
  storage: {
    group: 'data', title: { en: 'Storage', zh: '键值存储' },
    gives: ['Storage'],
    does: { en: 'Keep values by key in a local file', zh: '按键把值存进本地文件' },
  },
  sqlite: {
    group: 'data', title: { en: 'SQLite', zh: 'SQLite' },
    gives: ['Rong.SQLite'],
    does: { en: 'A SQL database in a file or in memory', zh: '文件或内存里的 SQL 数据库' },
  },
  redis: {
    group: 'data', title: { en: 'Redis', zh: 'Redis' },
    gives: ['Rong.RedisClient'],
    does: { en: 'Talk to a Redis server, subscriptions included', zh: '连接 Redis 服务器，支持订阅' },
  },
  s3: {
    group: 'data', title: { en: 'S3', zh: 'S3' },
    gives: ['Rong.S3Client'],
    does: { en: 'Read and write S3-compatible object storage', zh: '读写兼容 S3 的对象存储' },
  },
  compression: {
    group: 'data', title: { en: 'Compression', zh: '压缩' },
    gives: ['Rong.gzip', 'Rong.zstdCompress'],
    does: { en: 'Pack and unpack bytes with gzip or Zstandard', zh: '用 gzip 或 Zstandard 压缩和解压' },
  },
};
