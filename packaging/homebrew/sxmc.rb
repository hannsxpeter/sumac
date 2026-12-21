class Sxmc < Formula
  desc "Reliable AI tool workflows, CLI drift checks, and workflow assertions"
  homepage "https://github.com/hannsxpeter/sumac"
  url "https://github.com/hannsxpeter/sumac/archive/refs/tags/v1.2.0.tar.gz"
  sha256 "545c23a0abba42392312ca38478241b224ca8fdbdd969decec3c6fec9ed6d249"
  license "MIT"
  head "https://github.com/hannsxpeter/sumac.git", branch: "master"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args(path: ".")
  end

  test do
    assert_match "sxmc", shell_output("#{bin}/sxmc --version")
  end
end
