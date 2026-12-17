#ifndef POCO_RUNNABLE_H_INCLUDED
#define POCO_RUNNABLE_H_INCLUDED

namespace Poco {

class Runnable {
 public:
  virtual ~Runnable() = default;
  virtual void run() = 0;
};

}  // namespace Poco

#endif  // POCO_RUNNABLE_H_INCLUDED
