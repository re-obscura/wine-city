// Stubs: dxil-spirv's SM5 (DXBC) paths are never taken for DXIL blobs; the real
// implementation lives in bc/module_dxbc_ir.cpp and pulls in all of dxbc-spirv.
#include "module.hpp"
#include "ir/ir_builder.h"
namespace LLVMBC
{
Module *parseDXBCIR(LLVMContext &, dxbc_spv::ir::Builder &) { return nullptr; }
Module *parseDXBCBinary(LLVMContext &, const void *, size_t) { return nullptr; }
}
