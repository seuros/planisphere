"""Summarise a TEAM Engine CTL execution log: counts per result, then each leaf failure.

The REST runner returns every test's log as a flat sibling `<log xml:base=".../<path>/log.xml">`;
`<testcall path="...">` links a test to its children.
"""
import collections
import sys
import xml.etree.ElementTree as ET

RESULTS = {"-1": "continue", "0": "best practice", "1": "pass", "2": "not tested",
           "3": "skipped", "4": "warning", "5": "inherited failure", "6": "fail"}
BASE = "{http://www.w3.org/XML/1998/namespace}base"

root = ET.parse(sys.argv[1]).getroot()
logs = {}
for log in root.iter("log"):
    base = log.get(BASE, "")
    if "/rest/" in base:
        logs[base.split("/rest/", 1)[1].removesuffix("/log.xml")] = log


def result(log):
    end = log.find("endtest")
    return RESULTS.get(end.get("result") if end is not None else "", "unknown")


counts = collections.Counter(result(log) for log in logs.values())
print(dict(counts))
for path, log in logs.items():
    if result(log) != "fail":
        continue
    children = [logs.get(tc.get("path")) for tc in log.findall("testcall")]
    if any(c is not None and result(c) in ("fail", "inherited failure") for c in children):
        continue
    start = log.find("starttest")
    print(f"\nFAIL {start.get('prefix')}:{start.get('local-name')}: "
          f"{' '.join((start.findtext('assertion') or '').split())}")
    for element in log.iter():
        if element.tag.endswith("message") and (element.text or "").strip():
            print(f"   {' '.join(element.text.split())[:500]}")
sys.exit(1 if counts["fail"] else 0)
