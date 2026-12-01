// IPv4/IPv6 字面量校验与 host:port 编解码（与 Go net.SplitHostPort / JoinHostPort 口径一致）。

function parseIPv4(host: string): number[] | null {
  const parts = host.split(".");
  if (parts.length !== 4) {
    return null;
  }
  const out: number[] = [];
  for (const part of parts) {
    if (!/^(?:0|[1-9]\d*)$/.test(part)) {
      return null;
    }
    const n = Number(part);
    if (n < 0 || n > 255) {
      return null;
    }
    out.push(n);
  }
  return out;
}

function parseIPv6(host: string): number[] | null {
  if (!host.includes(":")) {
    return null;
  }
  const halves = host.split("::");
  if (halves.length > 2) {
    return null;
  }
  const parsePart = (text: string): number[] | null => {
    if (text === "") {
      return [];
    }
    const groups = text.split(":");
    const nums: number[] = [];
    for (let i = 0; i < groups.length; i += 1) {
      const seg = groups[i]!;
      if (i === groups.length - 1 && seg.includes(".")) {
        const v4 = parseIPv4(seg);
        if (v4 === null) {
          return null;
        }
        nums.push((v4[0]! << 8) | v4[1]!, (v4[2]! << 8) | v4[3]!);
        continue;
      }
      if (!/^[0-9a-fA-F]{1,4}$/.test(seg)) {
        return null;
      }
      nums.push(parseInt(seg, 16));
    }
    return nums;
  };

  const left = parsePart(halves[0]!);
  if (left === null) {
    return null;
  }
  if (halves.length === 1) {
    return left.length === 8 ? left : null;
  }
  const right = parsePart(halves[1]!);
  if (right === null) {
    return null;
  }
  const missing = 8 - left.length - right.length;
  if (missing < 1) {
    return null;
  }
  return [...left, ...new Array<number>(missing).fill(0), ...right];
}

export function isIP(host: string): 0 | 4 | 6 {
  if (parseIPv4(host) !== null) {
    return 4;
  }
  if (parseIPv6(host) !== null) {
    return 6;
  }
  return 0;
}

/** 判断 IP 字面量是否为回环地址（127.0.0.0/8 或 ::1），拒绝主机名。 */
export function isLoopbackIP(host: string): boolean {
  const v4 = parseIPv4(host);
  if (v4 !== null) {
    return v4[0] === 127;
  }
  const v6 = parseIPv6(host);
  if (v6 !== null) {
    for (let i = 0; i < 7; i += 1) {
      if (v6[i] !== 0) {
        return false;
      }
    }
    return v6[7] === 1;
  }
  return false;
}

/** 拆分 host:port（支持 [::1]:8080）。 */
export function splitHostPort(address: string): { host: string; portText: string } | null {
  if (address.startsWith("[")) {
    const end = address.indexOf("]");
    if (end < 0 || address[end + 1] !== ":") {
      return null;
    }
    return { host: address.slice(1, end), portText: address.slice(end + 2) };
  }
  const first = address.indexOf(":");
  const last = address.lastIndexOf(":");
  if (first < 0 || first !== last) {
    return null;
  }
  return { host: address.slice(0, first), portText: address.slice(first + 1) };
}

export function formatHostPort(host: string, port: number): string {
  return host.includes(":") ? `[${host}]:${port}` : `${host}:${port}`;
}
