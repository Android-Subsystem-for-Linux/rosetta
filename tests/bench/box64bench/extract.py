#!/usr/bin/env python3
"""Turn a pinned Box64 dump into same-byte native/Engine ELF fixtures."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import struct
import subprocess


class Extraction:
    BASE = 0x1000000
    EMU = 0x1800000
    STACK = 0x1801ff0
    ROOT = 0x1802000
    RETURN_PC = 0x1003ff0
    FUNCTIONS = ('integer', 'memory', 'heapsort', 'tree', 'parser')

    def __init__(self, args):
        self.args = args
        self.elf = args.elf.read_bytes()
        self.blocks = self.parse_dump(args.dump.read_text())
        self.image = bytearray(self.EMU - self.BASE)
        self.symbols = {}
        phoff = struct.unpack_from('<Q', self.elf, 32)[0]
        phsize, phnum = struct.unpack_from('<HH', self.elf, 54)
        for index in range(phnum):
            kind, flags, offset, address, _, size, _, _ = struct.unpack_from('<IIQQQQQQ', self.elf, phoff + index * phsize)
            if kind == 1:
                if address < self.BASE or address + size > self.EMU:
                    raise ValueError('benchmark ELF layout changed')
                self.image[address - self.BASE:address - self.BASE + size] = self.elf[offset:offset + size]
        text = subprocess.check_output([args.nm, '-n', '-S', str(args.elf)]).decode()
        for line in text.splitlines():
            fields = line.split()
            if len(fields) == 4:
                self.symbols[fields[3]] = (int(fields[0], 16), int(fields[1], 16))
        self.checksums = self.initialize()

    @staticmethod
    def parse_dump(text):
        blocks, block, pc, instruction, pending = [], None, None, None, None
        for line in text.splitlines():
            header = re.search(r'Emitting (\d+) bytes for (\d+) x64 bytes \(native=(\d+), table64=(\d+).*entry=(0x[0-9a-f]+)', line)
            if header:
                emitted, xbytes, native, table, entry = [int(value, 0) if value.startswith('0x') else int(value) for value in header.groups()]
                block = {'entry': entry, 'emitted': emitted, 'native': native, 'table': table,
                         'words': {}, 'literals': {}, 'instructions': {}, 'xbytes': xbytes}
                blocks.append(block)
                continue
            if block is None:
                continue
            item = re.match(r'New Instruction x64:(0x[0-9a-f]+), native:(0x[0-9a-f]+)', line)
            if item:
                instruction, pc = map(lambda value: int(value, 16), item.groups())
                block['instructions'][instruction] = pc
                block.setdefault('xentry', instruction)
                continue
            item = re.match(r'\[BOX64\] (0x[0-9a-f]+): \d+ emitted opcodes', line)
            if item:
                pc = int(item[1], 16)
                continue
            item = re.match(r'  Table64(C?): (0x[0-9a-f]+)', line)
            if item:
                pending = (bool(item[1]), int(item[2], 16))
                continue
            item = re.match(r'\t([0-9a-f]{8})\t', line)
            if item:
                word = int(item[1], 16)
                if pc in block['words']:
                    raise ValueError('duplicate emitted address')
                block['words'][pc] = word
                if pending:
                    if word & 0xff000000 != 0x58000000:
                        raise ValueError('table relocation is not LDR literal')
                    offset = (word >> 5) & 0x7ffff
                    if offset & 0x40000:
                        offset -= 0x80000
                    target = pc + offset * 4
                    value = (*pending, instruction)
                    if target in block['literals'] and block['literals'][target][:2] != value[:2]:
                        raise ValueError('inconsistent literal relocation')
                    block['literals'][target] = value
                    pending = None
                pc += 4
            if line.startswith('---- END OF BLOCK'):
                if len(block['words']) * 4 != block['emitted']:
                    raise ValueError('incomplete Box64 instruction dump')
                block = None
        if not blocks:
            raise ValueError('no emitted blocks')
        return blocks

    def write_u64(self, address, values):
        offset = address - self.BASE
        data = b''.join(struct.pack('<Q', value & ((1 << 64) - 1)) for value in values)
        self.image[offset:offset + len(data)] = data

    def initialize(self):
        mask = (1 << 64) - 1
        values, state = [], 0x123456789abcdef0
        for index in range(131072):
            state ^= state << 13 & mask
            state ^= state >> 7
            state ^= state << 17 & mask
            values.append(state)
        self.write_u64(self.symbols['values'][0], values)
        self.write_u64(self.symbols['sorted'][0], values)
        self.write_u64(self.symbols['words'][0], values * 2)
        self.write_u64(self.symbols['nodes'][0], [item for index, value in enumerate(values) for item in (value, index * 2 + 1, index * 2 + 2)])
        pattern = b'{"name":"item_123","value":987654321,"flag":true}\n'
        text = (pattern * (524288 // len(pattern) + 1))[:524288]
        offset = self.symbols['text'][0] - self.BASE
        self.image[offset:offset + len(text)] = text
        value = values[0]
        for index in range(2000000):
            value ^= value >> 13
            value = value * 0x9e3779b185ebca87 & mask
            value = ((value << 17 | value >> 47) + index) & mask
        words, total = values * 2, 0
        for turn in range(16):
            for index, item in enumerate(words):
                item = ((item << 9 | item >> 55) + index + turn) & mask
                words[index] = item
                total = (total + item) & mask
        # An independent tokenization oracle, outside every measurement.
        token_sum = 0
        for token in re.finditer(rb'\d+|"(?:[^"\\]|\\.)*"', text):
            raw = token[0]
            if raw.startswith(b'"'):
                token_sum += sum(raw[1:-1])
            else:
                token_sum += int(raw)
        # The final partial quoted string has no closing quote in this fixture.
        tail = text[text.rfind(b'\n') + 1:]
        if tail.count(b'"') % 2:
            token_sum += sum(tail[tail.rfind(b'"') + 1:])
        return {'integer': value, 'memory': total, 'heapsort': sorted(values)[65536],
                'tree': sum(values) * 16 & mask, 'parser': token_sum * 8 & mask,
                'empty_return': 0}

    def transfer(self, pc):
        raw = self.elf_bytes(pc, 6)
        if raw[0] in (0xe8, 0xe9):
            return pc + 5 + struct.unpack_from('<i', raw, 1)[0]
        if 0x70 <= raw[0] <= 0x7f or raw[0] == 0xeb:
            return pc + 2 + struct.unpack_from('<b', raw, 1)[0]
        if raw[:1] == b'\x0f' and 0x80 <= raw[1] <= 0x8f:
            return pc + 6 + struct.unpack_from('<i', raw, 2)[0]
        raise ValueError(f'unknown original transfer at {pc:#x}')

    def elf_bytes(self, address, size):
        return bytes(self.image[address - self.BASE:address - self.BASE + size])

    @staticmethod
    def load(register, value):
        return [f'movz x{register}, #{value & 65535}'] + [
            f'movk x{register}, #{value >> shift & 65535}, lsl #{shift}'
            for shift in (16, 32, 48) if value >> shift & 65535]

    def generate(self, name):
        original = 'integer' if name == 'empty_return' else name
        begin, size = self.symbols[original]
        blocks = [block for block in self.blocks if begin <= block['xentry'] < begin + size]
        if not blocks:
            raise ValueError('missing function ' + name)
        labels = {block['xentry']: f'block_{index}' for index, block in enumerate(blocks)}
        if name == 'empty_return':
            labels[begin] = 'return_only'
        cells = {}
        for block in blocks:
            for constant, value, instruction in block['literals'].values():
                if constant and value != 0x58:
                    raise ValueError('unreviewed Box64 native constant')
                if not constant and value >= 1 << 32:
                    target = self.transfer(instruction)
                    if target not in labels:
                        raise ValueError(f'uncaptured jump target {target:#x}')
                    cells[value] = target
        repeats = {'tree': 16, 'parser': 8}.get(name, 1)
        frame, sum_offset, repeat_offset = 800, 752, 760
        assembly = ['.text', '.balign 16', '.global _start', '.type _start,%function', '_start:', f'sub sp, sp, #{frame}']
        assembly += [f'stp x{index}, x{index + 1}, [sp, #{(index - 1) * 8}]' for index in range(1, 31, 2)]
        assembly += [f'stp q{index}, q{index + 1}, [sp, #{240 + index * 16}]' for index in range(0, 32, 2)]
        assembly += [f'str xzr, [sp, #{sum_offset}]', f'mov x1, #{repeats}', f'str x1, [sp, #{repeat_offset}]', 'iteration:']
        for register in range(1, 30):
            assembly += self.load(register, 0x1000 + register)
        assembly += [f'movi v{index}.16b, #{index + 1}' for index in range(32)]
        for register, value in [(0, self.EMU), (10, 0), (14, self.STACK), (17, 0), (26, 0x202), (27, begin)]:
            assembly += self.load(register, value)
        assembly += self.load(1, self.RETURN_PC)
        assembly += ['str x1, [x14]', 'b ' + ('return_only' if name == 'empty_return' else labels[begin]), 'after_body:',
                     f'ldr x1, [sp, #{sum_offset}]', 'add x1, x1, x10', f'str x1, [sp, #{sum_offset}]',
                     f'ldr x1, [sp, #{repeat_offset}]', 'subs x1, x1, #1', f'str x1, [sp, #{repeat_offset}]', 'b.ne iteration',
                     f'ldr x0, [sp, #{sum_offset}]']
        assembly += [f'ldp q{index}, q{index + 1}, [sp, #{240 + index * 16}]' for index in range(0, 32, 2)]
        assembly += [f'ldp x{index}, x{index + 1}, [sp, #{(index - 1) * 8}]' for index in range(1, 31, 2)]
        assembly += [f'add sp, sp, #{frame}', 'ret', '.size _start, .-_start']
        for index, block in enumerate(blocks):
            entry = block['entry']
            selected = block['words']
            start = 0
            if name == 'empty_return':
                ret_pc = max(block['instructions'])
                start = block['instructions'][ret_pc] - entry
                assembly += ['.balign 8', 'return_only:']
            else:
                assembly += ['.balign 8', labels[block['xentry']] + ':']
            for address in range(entry + start, entry + block['native'], 4):
                assembly.append(f'.word 0x{selected.get(address, 0xd503201f):08x} // original {address:#x}')
            for address in range(entry + block['native'], entry + block['native'] + block['table'], 8):
                if address not in block['literals']:
                    raise ValueError('missing literal slot')
                constant, value, _ = block['literals'][address]
                expression = 'jump_root' if constant else f'jump_cell_{value:x}' if value in cells else hex(value)
                assembly += ['.quad ' + expression]
            assembly += ['.rept 8', '.word 0xd4207f60', '.endr']
        assembly += ['.section .image,"aw"', '.balign 4096', '.incbin "' + str((self.args.out / 'image.bin').resolve()) + '"',
                     '.zero 4096', '.zero 4096', 'jump_root:', '.quad jump_middle', '.zero 4088',
                     'jump_middle:', '.zero 8192', '.quad jump_leaves', '.zero 4088', 'jump_leaves:']
        table = {pc & 0x3fff: label for pc, label in labels.items()}
        table[self.RETURN_PC & 0x3fff] = 'after_body'
        offset = 0
        for key, label in sorted(table.items()):
            assembly += [f'.zero {key * 8 - offset}', '.quad ' + label]
            offset = key * 8 + 8
        assembly += [f'.zero {131072 - offset}']
        for cell, target in cells.items():
            assembly += [f'jump_cell_{cell:x}:', '.quad ' + labels[target]]
        assembly += ['.balign 4096']
        path = self.args.out / (name + '.S')
        path.write_text('\n'.join(assembly) + '\n')
        target = self.args.out / (name + '.elf')
        subprocess.run([self.args.clang, '-nostdlib', '-static', '-Wl,--build-id=none', '-Wl,-T,' + str(self.args.out / 'fixture.ld'), str(path), '-o', str(target)], check=True)
        return {'name': name, 'file': target.name, 'checksum': self.checksums[name],
                'repeats': repeats, 'x64_entry': begin, 'box64_blocks': len(blocks),
                'elf_sha256': hashlib.sha256(target.read_bytes()).hexdigest(),
                'relocations': {'jump_root': 'const_jmptbl48 (0x58)', 'cells': {hex(key): hex(value) for key, value in cells.items()}},
                'original_instruction_sha256': hashlib.sha256(b''.join(struct.pack('<I', word) for block in blocks for _, word in sorted(block['words'].items()))).hexdigest()}

    def run(self):
        self.args.out.mkdir(parents=True, exist_ok=False)
        (self.args.out / 'image.bin').write_bytes(self.image)
        (self.args.out / 'fixture.ld').write_text('ENTRY(_start)\nPHDRS { code PT_LOAD FLAGS(5); data PT_LOAD FLAGS(6); }\nSECTIONS { . = 0x10000; .text : { *(.text) } :code . = 0x1000000; .image : { *(.image) } :data /DISCARD/ : { *(.note*) *(.comment*) } }\n')
        cases = [self.generate(name) for name in ('empty_return', *self.FUNCTIONS)]
        record = {'benchmark_sha256': hashlib.sha256(self.elf).hexdigest(),
                  'dump_sha256': hashlib.sha256(self.args.dump.read_bytes()).hexdigest(),
                  'extractor_sha256': hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                  'scope': 'actual Box64 ARM64 blocks; unchanged instruction words; ELF relocation of literal jump-table pointers; C ABI save/restore and one terminal marker outside the Box64 body; no syscalls in body',
                  'cases': cases}
        (self.args.out / 'manifest.json').write_text(json.dumps(record, indent=2) + '\n')
        print(json.dumps(record, indent=2))

    @classmethod
    def main(cls):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--elf', type=Path, required=True)
        parser.add_argument('--dump', type=Path, required=True)
        parser.add_argument('--nm', required=True)
        parser.add_argument('--clang', required=True)
        parser.add_argument('--out', type=Path, required=True)
        cls(parser.parse_args()).run()


if __name__ == '__main__':
    Extraction.main()
