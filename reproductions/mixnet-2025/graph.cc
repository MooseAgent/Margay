// SPDX-License-Identifier: MIT
//
// writes the iteration of examples/mixnet_2025.rs as a task graph for MixNet's simulator:
//
//   graph <file> <layers> <expert> <attention>
//
// both times in ms

#include "taskgraph_generated.h"

#include <cstdlib>
#include <fstream>
#include <string>
#include <vector>

using namespace FlatBufTaskGraph;

constexpr uint32_t GROUPS = 2, EXPERTS = 8, PARTS = 8, GROUP = EXPERTS * PARTS;
// of a GPU in an exchange, by expert: 32,768 tokens of 3,072 bytes
constexpr uint64_t BYTES = 32'768 * 3'072 / EXPERTS;

struct Operation {
    SimTaskType type;
    std::string name;
    int layer;
    float ms;
    std::vector<uint64_t> gpus, next = {};
    int waits = 0;
};

std::vector<Operation> operations;

// what a group does, one after the other
struct Group {
    uint64_t first;
    std::vector<size_t> before = {};

    void then(std::vector<Operation> all)
    {
        std::vector<size_t> now;
        for (Operation &operation : all) {
            operation.waits = before.size();
            for (size_t other : before)
                operations[other].next.push_back(operations.size() + 1);
            now.push_back(operations.size());
            operations.push_back(operation);
        }
        before = now;
    }

    void compute(SimTaskType type, const char *name, int layer, float ms)
    {
        std::vector<Operation> all;
        for (uint64_t gpu = first; gpu < first + GROUP; gpu++)
            all.push_back({type, name, layer, ms, {gpu}});
        then(all);
    }

    void exchange(const char *name, int layer)
    {
        Operation all = {SimTaskType_TASK_ALLTOALL, name, layer, 0, {}};
        for (uint64_t gpu = first; gpu < first + GROUP; gpu++)
            all.gpus.push_back(gpu);
        then({all});
    }
};

int main(int argc, char **argv)
{
    if (argc != 5)
        return 2;
    const int layers = std::atoi(argv[2]);
    const float expert = std::atof(argv[3]), attention = std::atof(argv[4]);
    for (uint32_t number = 0; number < GROUPS; number++) {
        Group group = {number * GROUP};
        for (int layer = 0; layer < layers; layer++) {
            group.compute(SimTaskType_TASK_FORWARD, "Attention", layer, attention);
            group.exchange("GROUP_BY forward all2all", layer);
            group.compute(SimTaskType_TASK_FORWARD, "Expert", layer, expert);
            group.exchange("AGGREGATE forward all2all", layer);
        }
        for (int layer = layers - 1; layer >= 0; layer--) {
            // the circuits change once this begins
            group.compute(SimTaskType_TASK_BACKWARD, "Aggregate", layer, 0);
            group.exchange("AGGREGATE backward all2all", layer);
            group.compute(SimTaskType_TASK_BACKWARD, "Expert", layer, 2 * expert);
            group.exchange("GROUP_BY backward all2all", layer);
            group.compute(SimTaskType_TASK_BACKWARD, "Attention", layer, 2 * attention);
        }
    }

    flatbuffers::FlatBufferBuilder builder;
    std::vector<flatbuffers::Offset<Task>> tasks;
    for (const Operation &operation : operations) {
        const bool exchange = operation.type == SimTaskType_TASK_ALLTOALL;
        tasks.push_back(CreateTaskDirect(builder, operation.type, tasks.size() + 1,
            operation.gpus[0], operation.ms, exchange ? BYTES : 0, operation.waits,
            &operation.next, &operation.gpus, &operation.gpus, operation.name.c_str(),
            operation.name.c_str(), 0, operation.layer));
    }
    std::vector<flatbuffers::Offset<Device>> devices;
    for (uint64_t gpu = 0; gpu < GROUPS * GROUP; gpu++)
        devices.push_back(CreateDevice(builder, DeviceType_DEVICE_COMP_GPU, gpu, gpu, gpu));
    builder.Finish(CreateTaskGraphDirect(builder, PARTS, GROUPS * GROUP, 0, 0, 0, nullptr, &tasks,
        &devices, GROUPS, PARTS, 1, EXPERTS));
    std::ofstream file(argv[1], std::ios::binary);
    file.write(reinterpret_cast<const char *>(builder.GetBufferPointer()), builder.GetSize());
    return file.good() ? 0 : 1;
}
