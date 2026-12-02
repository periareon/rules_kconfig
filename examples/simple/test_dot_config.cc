// Reads the `.config` of the build, as a program that carries its
// configuration would (the kernel's /proc/config.gz), and checks the lines
// the build is expected to have.
//
// Arguments: the runfiles path of the `.config`, then the expected lines; a
// line given as `!PREFIX` is one no line of the file may start with.

#include <fstream>
#include <iostream>
#include <memory>
#include <set>
#include <string>

#include "rules_cc/cc/runfiles/runfiles.h"

using rules_cc::cc::runfiles::Runfiles;

int main(int argc, char** argv) {
    if (argc < 2) {
        std::cerr << "usage: " << argv[0] << " RLOCATIONPATH [LINE]..."
                  << std::endl;
        return 2;
    }
    std::string error;
    std::unique_ptr<Runfiles> runfiles(Runfiles::CreateForTest(&error));
    if (runfiles == nullptr) {
        std::cerr << error << std::endl;
        return 2;
    }
    std::string path = runfiles->Rlocation(argv[1]);
    // Binary, so that a `\r` the file should not have is seen.
    std::ifstream file(path, std::ios::binary);
    if (!file) {
        std::cerr << "cannot read " << path << std::endl;
        return 2;
    }
    std::set<std::string> lines;
    std::string line;
    while (std::getline(file, line)) {
        lines.insert(line);
    }

    int failed = 0;
    for (int i = 2; i < argc; i++) {
        std::string expected = argv[i];
        if (expected[0] == '!') {
            std::string prefix = expected.substr(1);
            for (const std::string& l : lines) {
                if (l.compare(0, prefix.size(), prefix) == 0) {
                    std::cerr << "FAIL: unexpected line: " << l << std::endl;
                    failed = 1;
                }
            }
        } else if (lines.count(expected) == 0) {
            std::cerr << "FAIL: missing line: " << expected << std::endl;
            failed = 1;
        }
    }
    return failed;
}
