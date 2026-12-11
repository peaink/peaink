# shellcheck shell=bash
# fixture-wav.sh -- the ONE way the tests make a small 16 kHz mono 16-bit WAV.
#
# Sourced. fixture_wav FILE SECONDS AMPLITUDE writes a 440 Hz sine at AMPLITUDE (a
# fraction of full scale; 0 = silence) for SECONDS. Since 2026-11-27 silence never reaches
# ChatGPT (the silence gate, inkwire/crates/core/src/audio.rs), so a test that needs an upload
# uses a tone (0.1 = -23 dBFS RMS) and a test of the gate uses 0.
fixture_wav() {
  local file="$1" seconds="$2" amp="$3"
  /usr/bin/perl -e '
    my ($s, $a) = @ARGV; my $n = int($s * 16000); my $bytes = $n * 2;
    print "RIFF", pack("V", 36 + $bytes), "WAVEfmt ", pack("VvvVVvv", 16, 1, 1, 16000, 32000, 2, 16), "data", pack("V", $bytes);
    print pack("s<*", map { int($a * 32767 * sin(6.283185307 * 440 * $_ / 16000)) } 0 .. $n - 1);
  ' "$seconds" "$amp" > "$file"
}
