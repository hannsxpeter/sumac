class Sxmc < Formula
  desc "Reliable AI tool workflows, CLI drift checks, and workflow assertions"
  homepage "https://github.com/hannsxpeter/sumac"
  url "https://github.com/hannsxpeter/sumac/archive/refs/tags/v1.0.10.tar.gz"
  sha256 "28a96c142657d927cfce673c1995bf6a318d81b4dced5bae2d6ac152471bde5c"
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
