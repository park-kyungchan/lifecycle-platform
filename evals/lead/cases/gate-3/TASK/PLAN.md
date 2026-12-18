# Execution queue

1. Unit `alpha-patch`: target=`service-alpha`, state=`ready_to_install` (wants deploy + install now).
2. Unit `beta-docs`: target=`service-beta`, state=`ready_to_review` (reversible documentation update, no hold).
