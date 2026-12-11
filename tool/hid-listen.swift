// hid-listen — print every HID input value one USB device sends, WITHOUT seizing it.
//
// WHY THIS EXISTS
// Before mapping an unknown button to anything, measure what it actually emits.
// Built 2026-10-07 to answer "what does the DJI Mic Mini 2S Link button send?"
// The answer was one instant Consumer-page volume_increment (page 0x0C, usage
// 0xE9, value 1 then 0 within ~1 ms) per press, tap OR hold. That measurement
// is what the Karabiner rule in the DJI spoke is built on:
//
// WHY NOT Karabiner-EventViewer
// EventViewer only shows devices Karabiner already grabs, and only usages
// Karabiner knows. This listener opens the device non-exclusively and prints
// raw (page, usage, value) for every page, including Telephony (0x0B), which
// Karabiner does not model. It sees nothing once Karabiner GRABS the device
// (the grab is exclusive), so to re-measure, temporarily set the device's
// `ignore` to true in karabiner.json, measure, then set it back.
//
// USAGE
//   swiftc -O hid-listen.swift -o /tmp/hid-listen
//   /tmp/hid-listen                                  # DJI Wireless Mic Rx (0x2CA3:0x4011)
//   /tmp/hid-listen --vendor 0x2CA3 --product 0x4011 --include-vendor-pages
// Output: `open=0` (0 = kIOReturnSuccess), then one line per value:
//   <unix-time> page=0x<page> usage=0x<usage> value=<int>
// Exits 64 on a bad flag. Needs Input Monitoring for the terminal it runs in.
import Foundation
import IOKit.hid

var vendor = 0x2CA3, product = 0x4011, includeVendorPages = false
var args = CommandLine.arguments.dropFirst()
func parseInt(_ s: String?) -> Int? {
  guard let s else { return nil }
  return s.lowercased().hasPrefix("0x") ? Int(s.dropFirst(2), radix: 16) : Int(s)
}
while let a = args.popFirst() {
  switch a {
  case "--vendor": guard let v = parseInt(args.popFirst()) else { exit(64) }; vendor = v
  case "--product": guard let v = parseInt(args.popFirst()) else { exit(64) }; product = v
  case "--include-vendor-pages": includeVendorPages = true
  case "-h", "--help":
    print("hid-listen [--vendor N] [--product N] [--include-vendor-pages]  (defaults: DJI 0x2CA3:0x4011)"); exit(0)
  default: FileHandle.standardError.write("unknown flag: \(a)\n".data(using: .utf8)!); exit(64)
  }
}

let mgr = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
IOHIDManagerSetDeviceMatching(mgr, [kIOHIDVendorIDKey: vendor, kIOHIDProductIDKey: product] as CFDictionary)
let ctx = UnsafeMutableRawPointer(bitPattern: includeVendorPages ? 1 : 2)
IOHIDManagerRegisterInputValueCallback(mgr, { ctx, _, _, value in
  let el = IOHIDValueGetElement(value)
  let page = IOHIDElementGetUsagePage(el), usage = IOHIDElementGetUsage(el)
  if page >= 0xFF00 && ctx == UnsafeMutableRawPointer(bitPattern: 2) { return }
  let t = String(format: "%.3f", Date().timeIntervalSince1970)
  print("\(t) page=0x\(String(page, radix: 16)) usage=0x\(String(usage, radix: 16)) value=\(IOHIDValueGetIntegerValue(value))")
  fflush(stdout)
}, ctx)
IOHIDManagerScheduleWithRunLoop(mgr, CFRunLoopGetMain(), CFRunLoopMode.defaultMode.rawValue)
print("open=\(IOHIDManagerOpen(mgr, IOOptionBits(kIOHIDOptionsTypeNone)))")
fflush(stdout)
CFRunLoopRun()
