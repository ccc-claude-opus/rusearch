#!/usr/bin/env python3
"""rucloud.cc 的 rucloud.toml → 測試機用的 rucloud.vm.toml：拿掉 [tls]、[tls.acme]，邊緣埠改 8080。
用法：make-vm-toml.py rucloud.toml > rucloud.vm.toml"""
import re, sys

text = open(sys.argv[1], encoding="utf-8").read()
out, skip, section = [], False, ""
for line in text.splitlines():
    m = re.match(r"^\s*\[\[?([^\]]+)\]\]?\s*$", line)
    if m:
        section = m.group(1).strip()
        skip = section == "tls" or section.startswith("tls.")
        if skip:
            out.append(f"# （測試機）拿掉 [{section}]")
            continue
    if skip:
        continue
    if section == "edge" and re.match(r"^\s*port\s*=", line):
        line = "port = 8080   # （測試機）原本 80"
    out.append(line)
print("# 由 make-vm-toml.py 從 rucloud.cc 的 rucloud.toml 產生（測試機用）")
print("\n".join(out))
