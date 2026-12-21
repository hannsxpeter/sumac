class Sxmc < Formula
  desc "Reliable AI tool workflows, CLI drift checks, and workflow assertions"
  homepage "https://github.com/hannsxpeter/sumac"
  url "https://github.com/hannsxpeter/sumac/archive/refs/tags/v2.0.1.tar.gz"
  sha256 "d0879e2abfddd933df9fb001921d56ecf2b78daf98472756e8f1b161f5982ee7"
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
