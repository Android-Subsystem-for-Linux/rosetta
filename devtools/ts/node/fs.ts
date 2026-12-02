import "./globals";
import * as os from "os";
import * as std from "std";
import * as sys from "devtools:sys";
import path from "./path";

export interface FsError extends Error {
  errno: number;
  code: string;
  path?: string;
}

const ERRNO_CODES: Record<number, string> = {
  1: "EPERM",
  2: "ENOENT",
  5: "EIO",
  9: "EBADF",
  13: "EACCES",
  17: "EEXIST",
  20: "ENOTDIR",
  21: "EISDIR",
  22: "EINVAL",
};

function makeFsError(syscall: string, errno: number, target?: string): FsError {
  const code = ERRNO_CODES[errno] ?? `ERRNO_${errno}`;
  const detail = std.strerror(errno);
  const message =
    target !== undefined ? `${syscall} "${target}": ${detail}` : `${syscall}: ${detail}`;
  const err = new Error(message) as FsError;
  err.errno = errno;
  err.code = code;
  if (target !== undefined) {
    err.path = target;
  }
  return err;
}

export interface Stats {
  readonly mode: number;
  readonly size: number;
  isFile(): boolean;
  isDirectory(): boolean;
  isSocket(): boolean;
  isSymbolicLink(): boolean;
}

function wrapStat(st: os.StatResult): Stats {
  const type = st.mode & os.S_IFMT;
  return {
    mode: st.mode,
    size: st.size,
    isFile: () => type === os.S_IFREG,
    isDirectory: () => type === os.S_IFDIR,
    isSocket: () => type === os.S_IFSOCK,
    isSymbolicLink: () => type === os.S_IFLNK,
  };
}

export type OpenFlag = "r" | "w" | "wx" | "a";

function flagsOf(flag: OpenFlag): number {
  switch (flag) {
    case "r":
      return os.O_RDONLY;
    case "w":
      return os.O_WRONLY | os.O_CREAT | os.O_TRUNC;
    case "wx":
      return os.O_WRONLY | os.O_CREAT | os.O_EXCL;
    case "a":
      return os.O_WRONLY | os.O_CREAT | os.O_APPEND;
  }
}

export function openSync(filePath: string, flag: OpenFlag = "r", mode = 0o644): number {
  const fd = os.open(filePath, flagsOf(flag), mode);
  if (fd < 0) {
    throw makeFsError("open", -fd, filePath);
  }
  return fd;
}

export function closeSync(fd: number): void {
  const rc = os.close(fd);
  if (rc < 0) {
    throw makeFsError("close", -rc);
  }
}

export function readSync(
  fd: number,
  buffer: Uint8Array,
  offset = 0,
  length = buffer.length - offset,
): number {
  const n = os.read(fd, buffer.buffer as ArrayBuffer, buffer.byteOffset + offset, length);
  if (n < 0) {
    throw makeFsError("read", -n);
  }
  return n;
}

export function writeSync(
  fd: number,
  data: Uint8Array | string,
  offset = 0,
  length?: number,
): number {
  const bytes = typeof data === "string" ? new TextEncoder().encode(data) : data;
  const count = length ?? bytes.length - offset;
  let written = 0;
  while (written < count) {
    const n = os.write(
      fd,
      bytes.buffer as ArrayBuffer,
      bytes.byteOffset + offset + written,
      count - written,
    );
    if (n < 0) {
      throw makeFsError("write", -n);
    }
    written += n;
  }
  return written;
}

export function readFileSync(filePath: string): Uint8Array;
export function readFileSync(filePath: string, encoding: "utf8"): string;
export function readFileSync(filePath: string, encoding?: "utf8"): Uint8Array | string {
  const fd = openSync(filePath, "r");
  try {
    const chunks: Uint8Array[] = [];
    let total = 0;
    const scratch = new Uint8Array(65536);
    for (;;) {
      const n = readSync(fd, scratch, 0, scratch.length);
      if (n === 0) {
        break;
      }
      chunks.push(scratch.slice(0, n));
      total += n;
    }
    const merged = new Uint8Array(total);
    let pos = 0;
    for (const chunk of chunks) {
      merged.set(chunk, pos);
      pos += chunk.length;
    }
    return encoding === "utf8" ? new TextDecoder().decode(merged) : merged;
  } finally {
    closeSync(fd);
  }
}

export function writeFileSync(
  filePath: string,
  data: Uint8Array | string,
  options?: { flag?: OpenFlag; mode?: number },
): void {
  const fd = openSync(filePath, options?.flag ?? "w", options?.mode ?? 0o644);
  try {
    writeSync(fd, data);
  } finally {
    closeSync(fd);
  }
}

export function statSync(filePath: string): Stats {
  const [st, err] = os.stat(filePath);
  if (err !== 0 || st === null) {
    throw makeFsError("stat", err, filePath);
  }
  return wrapStat(st);
}

export function lstatSync(filePath: string): Stats {
  const [st, err] = os.lstat(filePath);
  if (err !== 0 || st === null) {
    throw makeFsError("lstat", err, filePath);
  }
  return wrapStat(st);
}

export function unlinkSync(filePath: string): void {
  const rc = os.remove(filePath);
  if (rc < 0) {
    throw makeFsError("unlink", -rc, filePath);
  }
}

export function chmodSync(filePath: string, mode: number): void {
  sys.chmod(filePath, mode);
}

export function mkdirSync(
  dirPath: string,
  options?: { recursive?: boolean; mode?: number },
): void {
  const mode = options?.mode ?? 0o777;
  if (options?.recursive !== true) {
    const rc = os.mkdir(dirPath, mode);
    if (rc < 0) {
      throw makeFsError("mkdir", -rc, dirPath);
    }
    return;
  }
  const normalized = path.normalize(dirPath);
  if (normalized === "" || normalized === "." || normalized === "/") {
    return;
  }
  const missing: string[] = [];
  let cursor = normalized;
  for (;;) {
    const [st, err] = os.stat(cursor);
    if (err === 0 && st !== null) {
      if ((st.mode & os.S_IFMT) !== os.S_IFDIR) {
        throw makeFsError("mkdir", 20, cursor);
      }
      break;
    }
    missing.push(cursor);
    const parent = path.dirname(cursor);
    if (parent === cursor) {
      break;
    }
    cursor = parent;
  }
  for (let i = missing.length - 1; i >= 0; i -= 1) {
    const target = missing[i]!;
    const rc = os.mkdir(target, mode);
    if (rc < 0) {
      const [st, err] = os.stat(target);
      if (err !== 0 || st === null || (st.mode & os.S_IFMT) !== os.S_IFDIR) {
        throw makeFsError("mkdir", -rc, target);
      }
    }
  }
}

export function readdirSync(dirPath: string): string[] {
  const [entries, err] = os.readdir(dirPath);
  if (err !== 0 || entries === null) {
    throw makeFsError("readdir", err, dirPath);
  }
  return entries.filter((name) => name !== "." && name !== "..");
}

export function rmSync(
  targetPath: string,
  options?: { recursive?: boolean; force?: boolean },
): void {
  const [st, err] = os.lstat(targetPath);
  if (err !== 0 || st === null) {
    if (options?.force === true && err === 2) {
      return;
    }
    throw makeFsError("rm", err, targetPath);
  }
  if ((st.mode & os.S_IFMT) === os.S_IFDIR && options?.recursive === true) {
    for (const entry of readdirSync(targetPath)) {
      rmSync(path.join(targetPath, entry), options);
    }
  }
  const rc = os.remove(targetPath);
  if (rc < 0) {
    if (options?.force === true && -rc === 2) {
      return;
    }
    throw makeFsError("rm", -rc, targetPath);
  }
}

export default {
  openSync,
  closeSync,
  readSync,
  writeSync,
  readFileSync,
  writeFileSync,
  statSync,
  lstatSync,
  unlinkSync,
  chmodSync,
  mkdirSync,
  readdirSync,
  rmSync,
};
